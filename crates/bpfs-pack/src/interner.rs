use std::collections::HashMap;

/// Assigns each distinct string (raw bytes) a sequential index for a
/// generation's string table.
#[derive(Default)]
pub struct StringInterner {
    map: HashMap<Vec<u8>, u32>,
}

impl StringInterner {
    /// Interns raw bytes: UTF-8 text, or a name from `bpfs_core::strings::os_to_bytes`.
    pub fn intern(&mut self, s: impl AsRef<[u8]>) -> u32 {
        let s = s.as_ref();
        if let Some(&idx) = self.map.get(s) {
            return idx;
        }
        let idx = u32::try_from(self.map.len()).expect("too many interned strings");
        self.map.insert(s.to_vec(), idx);
        idx
    }

    /// Returns strings ordered by their assigned index (index == position).
    pub fn as_slices(&self) -> Vec<&[u8]> {
        let mut out: Vec<&[u8]> = vec![&[]; self.map.len()];
        for (s, &idx) in &self.map {
            out[idx as usize] = s;
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interns_dedupe_with_sequential_indices() {
        let mut i = StringInterner::default();
        assert_eq!(i.intern("a"), 0);
        assert_eq!(i.intern("b"), 1);
        assert_eq!(i.intern("a"), 0);
        assert_eq!(i.as_slices().len(), 2);
    }

    #[test]
    fn as_slices_matches_indices() {
        let mut i = StringInterner::default();
        let ia = i.intern("alpha");
        let ib = i.intern(b"be\xfft");
        let strs = i.as_slices();
        assert_eq!(strs[ia as usize], b"alpha");
        assert_eq!(strs[ib as usize], b"be\xfft");
    }
}
