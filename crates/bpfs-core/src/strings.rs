//! Shared helpers for a generation's decoded string table. Strings are
//! generation-local: a `name_stridx` on a `DirectoryEntry`/`FileEntry` only
//! makes sense relative to the string table of the generation it was
//! declared in.
//!
//! Entries are raw bytes. File names and symlink targets are stored as
//! [`OsStr::as_encoded_bytes`]: the exact bytes on Unix, WTF-8 (a lossless
//! superset of UTF-8) on Windows. Any name that is valid Unicode is plain
//! UTF-8 either way. Archive format version 2 only ever stored UTF-8.

use std::ffi::{OsStr, OsString};

use crate::errors::{ArchiveError, Result};

#[derive(Clone, Debug, Default)]
pub struct StringTable {
    strings: Vec<Vec<u8>>,
}

impl StringTable {
    pub fn new(strings: Vec<Vec<u8>>) -> Self {
        Self { strings }
    }

    pub fn len(&self) -> usize {
        self.strings.len()
    }

    pub fn is_empty(&self) -> bool {
        self.strings.is_empty()
    }

    pub fn get_bytes(&self, idx: u32) -> Result<&[u8]> {
        self.strings
            .get(idx as usize)
            .map(Vec::as_slice)
            .ok_or(ArchiveError::IndexOutOfBounds("StringTable index"))
    }

    /// The entry as UTF-8 text; errors if it is not valid UTF-8.
    pub fn get(&self, idx: u32) -> Result<&str> {
        std::str::from_utf8(self.get_bytes(idx)?)
            .map_err(|_| ArchiveError::Format(format!("string {idx} is not valid UTF-8")))
    }

    /// The entry as a native file name or path.
    pub fn get_os(&self, idx: u32) -> Result<OsString> {
        os_from_bytes(self.get_bytes(idx)?)
    }
}

/// Encodes a native name for the string table (see the module docs).
pub fn os_to_bytes(s: &OsStr) -> &[u8] {
    s.as_encoded_bytes()
}

/// Decodes a name stored by [`os_to_bytes`] on any platform. UTF-8 always
/// decodes; on Windows, other bytes decode only if they are WTF-8 (as written
/// by Windows), so names with raw non-UTF-8 bytes from Unix are an error.
pub fn os_from_bytes(bytes: &[u8]) -> Result<OsString> {
    if let Ok(s) = std::str::from_utf8(bytes) {
        return Ok(OsString::from(s));
    }
    platform_os_from_bytes(bytes)
}

#[cfg(unix)]
fn platform_os_from_bytes(bytes: &[u8]) -> Result<OsString> {
    use std::os::unix::ffi::OsStrExt;
    Ok(OsStr::from_bytes(bytes).to_os_string())
}

#[cfg(windows)]
fn platform_os_from_bytes(bytes: &[u8]) -> Result<OsString> {
    use std::os::windows::ffi::OsStringExt;
    let wide = wtf8_to_wide(bytes).ok_or_else(|| {
        ArchiveError::Format(format!(
            "name {} cannot be represented on Windows",
            String::from_utf8_lossy(bytes)
        ))
    })?;
    Ok(OsString::from_wide(&wide))
}

#[cfg(not(any(unix, windows)))]
fn platform_os_from_bytes(bytes: &[u8]) -> Result<OsString> {
    Err(ArchiveError::Format(format!(
        "name {} is not valid UTF-8",
        String::from_utf8_lossy(bytes)
    )))
}

/// Decodes WTF-8 (UTF-8 that may also encode lone surrogates) to UTF-16.
/// Returns `None` for anything else.
#[cfg_attr(not(windows), allow(dead_code))]
fn wtf8_to_wide(bytes: &[u8]) -> Option<Vec<u16>> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let b0 = bytes[i] as u32;
        let (len, init, min) = match b0 {
            0x00..=0x7F => (1, b0, 0),
            0xC2..=0xDF => (2, b0 & 0x1F, 0x80),
            0xE0..=0xEF => (3, b0 & 0x0F, 0x800),
            0xF0..=0xF4 => (4, b0 & 0x07, 0x10000),
            _ => return None,
        };
        let tail = bytes.get(i + 1..i + len)?;
        let mut cp = init;
        for &b in tail {
            if b & 0xC0 != 0x80 {
                return None;
            }
            cp = (cp << 6) | (b & 0x3F) as u32;
        }
        if cp < min || cp > 0x10FFFF {
            return None;
        }
        if cp >= 0x10000 {
            let v = cp - 0x10000;
            out.push(0xD800 | (v >> 10) as u16);
            out.push(0xDC00 | (v & 0x3FF) as u16);
        } else {
            out.push(cp as u16); // includes lone surrogates
        }
        i += len;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(items: &[&[u8]]) -> StringTable {
        StringTable::new(items.iter().map(|s| s.to_vec()).collect())
    }

    #[test]
    fn get_in_bounds() {
        let t = table(&[b"a", b"b"]);
        assert_eq!(t.get(0).unwrap(), "a");
        assert_eq!(t.get(1).unwrap(), "b");
    }

    #[test]
    fn get_out_of_bounds_errors() {
        let t = table(&[b"a"]);
        assert!(t.get(1).is_err());
        assert!(t.get_os(1).is_err());
    }

    #[test]
    fn empty_table() {
        let t = StringTable::default();
        assert!(t.is_empty());
        assert!(t.get(0).is_err());
    }

    #[test]
    fn non_utf8_entries_need_get_bytes_or_get_os() {
        let t = table(&[b"caf\xe9"]);
        assert!(t.get(0).is_err());
        assert_eq!(t.get_bytes(0).unwrap(), b"caf\xe9");
    }

    #[test]
    fn utf8_names_roundtrip_on_every_platform() {
        let name = OsStr::new("café 🌍");
        assert_eq!(os_to_bytes(name), "café 🌍".as_bytes());
        assert_eq!(os_from_bytes(os_to_bytes(name)).unwrap(), name);
    }

    #[cfg(unix)]
    #[test]
    fn unix_non_utf8_names_roundtrip() {
        use std::os::unix::ffi::OsStrExt;
        let name = OsStr::from_bytes(b"bad\xff\xfe.txt");
        assert_eq!(os_from_bytes(os_to_bytes(name)).unwrap(), name);
    }

    #[test]
    fn wtf8_decoding() {
        assert_eq!(wtf8_to_wide(b"a"), Some(vec![0x61]));
        assert_eq!(
            wtf8_to_wide("é🌍".as_bytes()),
            Some(vec![0xE9, 0xD83C, 0xDF0D])
        );
        // A lone surrogate (U+D800), as Windows can produce.
        assert_eq!(wtf8_to_wide(b"\xed\xa0\x80"), Some(vec![0xD800]));
        // Raw Latin-1 bytes are not WTF-8.
        assert_eq!(wtf8_to_wide(b"caf\xe9"), None);
        // Overlong encoding.
        assert_eq!(wtf8_to_wide(b"\xc0\xaf"), None);
    }
}
