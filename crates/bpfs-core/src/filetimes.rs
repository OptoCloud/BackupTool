use filetime::FileTime;
use std::fs::Metadata;
use std::io;
use std::time::SystemTime;

#[derive(Clone, Copy, Debug)]
pub struct FileTimes {
    pub created: i64,
    pub modified: i64,
    pub accessed: i64,
}

/// Convert a `FileTime` to 100-nanosecond intervals since the UNIX epoch.
///
/// This format is compatible with Windows FILETIME, using 100-nanosecond intervals,
/// and can represent timestamps from approximately 27277 BC to 31217 AD.
/// Returns the number of 100-nanosecond intervals since 1970-01-01 as an `i64`.
fn to_archive_time(ft: FileTime) -> i64 {
    let secs = ft.unix_seconds();
    let nsec = ft.nanoseconds();
    (secs * 10_000_000) + ((nsec / 100) as i64)
}

/// Convert a `Metadata` timestamp result to archive time, or `None` if the
/// platform or filesystem does not provide it.
fn system_time_to_archive(t: io::Result<SystemTime>) -> Option<i64> {
    t.ok().map(|t| to_archive_time(FileTime::from(t)))
}

impl FileTimes {
    pub fn merge_max(&mut self, other: &FileTimes) {
        self.created = self.created.max(other.created);
        self.modified = self.modified.max(other.modified);
        self.accessed = self.accessed.max(other.accessed);
    }

    pub fn from_metadata(meta: &Metadata) -> Self {
        let modified = system_time_to_archive(meta.modified()).unwrap_or(0);
        let accessed = system_time_to_archive(meta.accessed()).unwrap_or(modified);
        let created = system_time_to_archive(meta.created()).unwrap_or(modified);

        Self {
            created,
            modified,
            accessed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use filetime::FileTime;
    use std::fs::{self, File};
    use std::io::Write;
    use std::thread;
    use std::time::Duration;
    use tempfile::tempdir;

    /* ------------------------------------------------------------
     * to_archive_time
     * ------------------------------------------------------------ */

    #[test]
    fn archive_time_epoch() {
        let ft = FileTime::from_unix_time(0, 0);
        assert_eq!(super::to_archive_time(ft), 0);
    }

    #[test]
    fn archive_time_seconds_only() {
        let ft = FileTime::from_unix_time(1, 0);
        assert_eq!(super::to_archive_time(ft), 10_000_000);
    }

    #[test]
    fn archive_time_with_nanoseconds() {
        let ft = FileTime::from_unix_time(1, 123_456_789);
        let expected = 10_000_000 + (123_456_789 / 100) as i64;

        assert_eq!(super::to_archive_time(ft), expected);
    }

    #[test]
    fn archive_time_negative_timestamp() {
        let ft = FileTime::from_unix_time(-1, 0);
        assert_eq!(super::to_archive_time(ft), -10_000_000);
    }

    /* ------------------------------------------------------------
     * FileTimes::merge_max
     * ------------------------------------------------------------ */

    #[test]
    fn merge_max_basic() {
        let mut a = FileTimes {
            created: 10,
            modified: 20,
            accessed: 30,
        };

        let b = FileTimes {
            created: 15,
            modified: 5,
            accessed: 40,
        };

        a.merge_max(&b);

        assert_eq!(a.created, 15);
        assert_eq!(a.modified, 20);
        assert_eq!(a.accessed, 40);
    }

    #[test]
    fn merge_max_idempotent() {
        let mut a = FileTimes {
            created: 42,
            modified: 42,
            accessed: 42,
        };

        let b = a;
        a.merge_max(&b);

        assert_eq!(a.created, 42);
        assert_eq!(a.modified, 42);
        assert_eq!(a.accessed, 42);
    }

    /* ------------------------------------------------------------
     * FileTimes::from_metadata
     * ------------------------------------------------------------ */

    #[test]
    fn from_metadata_basic_sanity() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("file.txt");

        let mut f = File::create(&path).unwrap();
        writeln!(f, "test").unwrap();
        drop(f);

        let meta = fs::metadata(&path).unwrap();
        let ft = FileTimes::from_metadata(&meta);

        // All timestamps should be non-zero and reasonable
        assert!(ft.modified > 0);
        assert!(ft.accessed > 0);
        assert!(ft.created > 0);

        // Created should not be later than modified on sane filesystems
        assert!(ft.created <= ft.modified || cfg!(target_os = "linux"));
    }

    #[test]
    fn creation_time_fallbacks_to_modified() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("file.txt");

        File::create(&path).unwrap();
        let meta = fs::metadata(&path).unwrap();

        let modified = super::system_time_to_archive(meta.modified()).unwrap();

        let ft = FileTimes::from_metadata(&meta);

        // On platforms without creation time, created == modified
        if meta.created().is_err() {
            assert_eq!(ft.created, modified);
        }
    }

    #[test]
    fn timestamps_change_after_write() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("file.txt");

        {
            let mut f = File::create(&path).unwrap();
            writeln!(f, "first").unwrap();
        }

        let meta1 = fs::metadata(&path).unwrap();
        let ft1 = FileTimes::from_metadata(&meta1);

        thread::sleep(Duration::from_millis(10));

        {
            let mut f = File::create(&path).unwrap();
            writeln!(f, "second").unwrap();
        }

        let meta2 = fs::metadata(&path).unwrap();
        let ft2 = FileTimes::from_metadata(&meta2);

        assert!(ft2.modified >= ft1.modified);
    }
}
