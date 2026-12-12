use thiserror::Error;

#[derive(Debug, Error)]
pub enum ArchiveError {
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Compression error")]
    Compress,
    #[error("Decompression error")]
    Decompress,
    #[error("String table overflow")]
    StringTableOverflow,
    #[error("Archive format error: {0}")]
    Format(String),
    #[error("Checksum mismatch: {0}")]
    HashMismatch(&'static str),
    #[error("Unsupported compression type: {0}")]
    UnsupportedCompression(u8),
    #[error("Unsupported signature type: {0}")]
    UnsupportedSignature(u32),
    /// The 1-based snapshot number whose signature does not verify.
    #[error("snapshot #{0} has an invalid signature (wrong key, or it was modified)")]
    InvalidSignature(usize),
    /// The 1-based snapshot number that has no signature.
    #[error("snapshot #{0} is not signed")]
    Unsigned(usize),
    #[error("invalid key: {0}")]
    InvalidKey(String),
    /// Signing failed: the key, agent or security key could not sign.
    #[error("signing failed: {0}")]
    Signing(String),
    #[error("Index out of bounds: {0}")]
    IndexOutOfBounds(&'static str),
    #[error("Operation cancelled")]
    Cancelled,
}

pub type Result<T> = std::result::Result<T, ArchiveError>;
