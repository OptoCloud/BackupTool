#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompressionType {
    None = 0,   // No compression
    Lz4 = 1,    // Very fast, modest ratio
    Zstd = 2,   // Fast with a good ratio (default)
    Brotli = 3, // Great for web assets
    Lzma = 5,   // High ratio, slow (archive)
}

impl TryFrom<u8> for CompressionType {
    type Error = u8;
    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::None),
            1 => Ok(Self::Lz4),
            2 => Ok(Self::Zstd),
            3 => Ok(Self::Brotli),
            5 => Ok(Self::Lzma),
            other => Err(other),
        }
    }
}

/// Which physical `DataSection` of a generation a blob's bytes were written into.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SectionKind {
    /// Bytes known/assumed to already be compressed (media, archives, encrypted data) —
    /// stored as-is, concatenated with no further compression.
    Stored = 0,
    /// Everything else — concatenated then compressed as one unit for better ratio.
    Compressed = 1,
}

impl SectionKind {
    pub const COUNT: usize = 2;

    pub fn name(self) -> &'static str {
        match self {
            Self::Stored => "stored",
            Self::Compressed => "compressed",
        }
    }
}

impl TryFrom<u32> for SectionKind {
    type Error = u32;
    fn try_from(value: u32) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::Stored),
            1 => Ok(Self::Compressed),
            other => Err(other),
        }
    }
}

/// Signature scheme used to sign a generation's integrity hash.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignatureType {
    None = 0,
    Ed25519 = 1,
    /// An OpenSSH `SSHSIG` blob: SSH keys, agents and FIDO security keys.
    SshSig = 2,
    /// Raw `r || s`, ECDSA P-256 with SHA-256 (PKCS#11 tokens).
    EcdsaP256 = 3,
    /// Raw `r || s`, ECDSA P-384 with SHA-384 (PKCS#11 tokens).
    EcdsaP384 = 4,
}

impl TryFrom<u32> for SignatureType {
    type Error = u32;
    fn try_from(value: u32) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::None),
            1 => Ok(Self::Ed25519),
            2 => Ok(Self::SshSig),
            3 => Ok(Self::EcdsaP256),
            4 => Ok(Self::EcdsaP384),
            other => Err(other),
        }
    }
}
