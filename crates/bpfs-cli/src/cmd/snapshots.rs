use anyhow::{Context, Result};
use std::fs::File;
use std::io::BufReader;
use std::path::Path;

use bpfs_read::read_archive;

/// Formats archive time (100 ns ticks since the UNIX epoch) as UTC.
pub fn format_time(ticks: u64) -> String {
    let secs = (ticks / 10_000_000) as i64;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02} UTC",
        rem / 3600,
        rem / 60 % 60,
        rem % 60
    )
}

pub fn format_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut size = n as f64;
    let mut unit = 0;
    while size >= 1024.0 && unit < UNITS.len() - 1 {
        size /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{n} B")
    } else {
        format!("{size:.1} {}", UNITS[unit])
    }
}

pub fn run(archive: &str) -> Result<()> {
    let file = File::open(Path::new(archive)).with_context(|| format!("opening {archive}"))?;
    let archive_data = read_archive(BufReader::new(file)).context("failed to read archive")?;

    println!(
        "{:>4}  {:<23}  {:>8}  {:>10}  {:>10}  signed",
        "#", "created", "files", "size", "new data"
    );
    for s in archive_data.snapshots() {
        println!(
            "{:>4}  {:<23}  {:>8}  {:>10}  {:>10}  {}",
            s.number,
            format_time(s.created_at),
            s.file_count,
            format_bytes(s.total_bytes),
            format_bytes(s.new_bytes),
            if s.signed { "yes" } else { "no" }
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_utc_times() {
        assert_eq!(format_time(0), "1970-01-01 00:00:00 UTC");
        // 2000-02-29 12:34:56 UTC = 951827696 s
        assert_eq!(
            format_time(951_827_696 * 10_000_000),
            "2000-02-29 12:34:56 UTC"
        );
        // 2026-12-11 14:54:09 UTC = 1797000849 s
        assert_eq!(
            format_time(1_797_000_849 * 10_000_000),
            "2026-12-11 14:54:09 UTC"
        );
    }

    #[test]
    fn formats_bytes() {
        assert_eq!(format_bytes(5), "5 B");
        assert_eq!(format_bytes(1536), "1.5 KB");
    }
}
