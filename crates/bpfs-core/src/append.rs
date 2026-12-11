//! What a new snapshot needs to know about the archive it is appended to.

use std::collections::HashMap;

use crate::constants::{VERSION, ZERO_HASH};

/// A blob already stored in some generation of the archive being appended
/// to, so a new snapshot can reference it instead of storing it again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExistingBlob {
    pub generation_idx: u32,
    pub section_idx: u32,
    pub section_blob_idx: u32,
}

pub trait ExistingBlobLookup {
    fn find(&self, hash: &[u8; 32]) -> Option<ExistingBlob>;
}

/// No prior generations: every blob is new.
pub struct NoExistingBlobs;

impl ExistingBlobLookup for NoExistingBlobs {
    fn find(&self, _hash: &[u8; 32]) -> Option<ExistingBlob> {
        None
    }
}

/// Stored blobs by content hash.
#[derive(Clone, Debug, Default)]
pub struct BlobIndex(pub HashMap<[u8; 32], ExistingBlob>);

impl BlobIndex {
    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl ExistingBlobLookup for BlobIndex {
    fn find(&self, hash: &[u8; 32]) -> Option<ExistingBlob> {
        self.0.get(hash).copied()
    }
}

/// Where the next snapshot continues from: built for an existing archive by
/// `bpfs_read::Archive::append_point`, or [`AppendPoint::new_archive`].
#[derive(Clone, Debug)]
pub struct AppendPoint {
    pub format_version: u16,
    pub generation_idx: u32,
    pub previous_integrity_hash: [u8; 32],
    pub blobs: BlobIndex,
}

impl AppendPoint {
    pub fn new_archive() -> Self {
        Self {
            format_version: VERSION,
            generation_idx: 0,
            previous_integrity_hash: ZERO_HASH,
            blobs: BlobIndex::default(),
        }
    }
}
