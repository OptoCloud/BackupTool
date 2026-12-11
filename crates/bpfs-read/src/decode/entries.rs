use crate::io::ReadLeExt;
use std::io::{self, Read};

use bpfs_core::types::packed::{BlobEntry, DirectoryEntry, FileEntry, SymlinkEntry};

pub fn read_blob_entry<R: Read>(r: &mut R) -> io::Result<BlobEntry> {
    Ok(BlobEntry {
        raw_size: r.read_u64_le()?,
        generation_idx: r.read_u32_le()?,
        section_idx: r.read_u32_le()?,
        section_blob_idx: r.read_u32_le()?,
    })
}

pub fn read_directory_entry<R: Read>(r: &mut R) -> io::Result<DirectoryEntry> {
    Ok(DirectoryEntry {
        parent_id: r.read_u32_le()?,
        name_stridx: r.read_u32_le()?,
        created_at: r.read_u64_le()?,
        modified_at: r.read_u64_le()?,
    })
}

pub fn read_file_entry<R: Read>(r: &mut R) -> io::Result<FileEntry> {
    Ok(FileEntry {
        blob_idx: r.read_u32_le()?,
        dir_idx: r.read_u32_le()?,
        name_stridx: r.read_u32_le()?,
        created_at: r.read_u64_le()?,
        modified_at: r.read_u64_le()?,
    })
}

pub fn read_symlink_entry<R: Read>(r: &mut R) -> io::Result<SymlinkEntry> {
    Ok(SymlinkEntry {
        dir_idx: r.read_u32_le()?,
        name_stridx: r.read_u32_le()?,
        target_stridx: r.read_u32_le()?,
        flags: r.read_u32_le()?,
        created_at: r.read_u64_le()?,
        modified_at: r.read_u64_le()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use bpfs_pack::encode::entries::{
        write_blob_entry, write_directory_entry, write_file_entry, write_symlink_entry,
        SYMLINK_ENTRY_SIZE,
    };

    #[test]
    fn symlink_entry_roundtrip() {
        let e = SymlinkEntry {
            dir_idx: 1,
            name_stridx: 2,
            target_stridx: 3,
            flags: 1,
            created_at: 555,
            modified_at: 666,
        };
        let mut buf = Vec::new();
        write_symlink_entry(&mut buf, &e).unwrap();
        assert_eq!(buf.len(), SYMLINK_ENTRY_SIZE);
        let got = read_symlink_entry(&mut &buf[..]).unwrap();
        assert_eq!(e, got);
    }

    #[test]
    fn blob_entry_roundtrip() {
        let e = BlobEntry {
            raw_size: 12345,
            generation_idx: 1,
            section_idx: 2,
            section_blob_idx: 3,
        };
        let mut buf = Vec::new();
        write_blob_entry(&mut buf, &e).unwrap();
        let got = read_blob_entry(&mut &buf[..]).unwrap();
        assert_eq!(e, got);
    }

    #[test]
    fn directory_entry_roundtrip() {
        let e = DirectoryEntry {
            parent_id: 7,
            name_stridx: 2,
            created_at: 111,
            modified_at: 222,
        };
        let mut buf = Vec::new();
        write_directory_entry(&mut buf, &e).unwrap();
        let got = read_directory_entry(&mut &buf[..]).unwrap();
        assert_eq!(e, got);
    }

    #[test]
    fn file_entry_roundtrip() {
        let e = FileEntry {
            blob_idx: 4,
            dir_idx: 5,
            name_stridx: 6,
            created_at: 333,
            modified_at: 444,
        };
        let mut buf = Vec::new();
        write_file_entry(&mut buf, &e).unwrap();
        let got = read_file_entry(&mut &buf[..]).unwrap();
        assert_eq!(e, got);
    }
}
