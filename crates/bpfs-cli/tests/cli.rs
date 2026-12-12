//! End-to-end tests that run the real `bpfs-cli` binary.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tempfile::{tempdir, TempDir};

fn bpfs(args: &[&dyn AsRef<std::ffi::OsStr>]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_bpfs-cli"))
        .args(args.iter().map(|a| a.as_ref()))
        .output()
        .expect("failed to run bpfs-cli")
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[track_caller]
fn ok(out: Output) -> String {
    assert!(
        out.status.success(),
        "command failed: {}\nstdout:\n{}\nstderr:\n{}",
        out.status,
        stdout(&out),
        String::from_utf8_lossy(&out.stderr)
    );
    stdout(&out)
}

#[track_caller]
fn fails(out: Output) -> String {
    assert!(
        !out.status.success(),
        "command unexpectedly succeeded\nstdout:\n{}",
        stdout(&out)
    );
    String::from_utf8_lossy(&out.stderr).into_owned()
}

struct Fixture {
    _dir: TempDir,
    src: PathBuf,
    archive: PathBuf,
    root: PathBuf,
}

/// A source tree with nested directories, an empty directory and repeated
/// content, plus a path for the archive outside it.
fn fixture() -> Fixture {
    let dir = tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let src = root.join("src");
    fs::create_dir_all(src.join("docs/notes")).unwrap();
    fs::create_dir_all(src.join("empty")).unwrap();
    fs::create_dir_all(src.join("node_modules/pkg")).unwrap();
    fs::write(src.join("readme.txt"), "hello backup\n".repeat(100)).unwrap();
    fs::write(src.join("docs/a.md"), "# A\n").unwrap();
    fs::write(src.join("docs/notes/b.md"), "# B\n").unwrap();
    fs::write(src.join("docs/copy-of-a.md"), "# A\n").unwrap();
    fs::write(
        src.join("data.bin"),
        (0..=255u8).cycle().take(70_000).collect::<Vec<_>>(),
    )
    .unwrap();
    fs::write(src.join("node_modules/pkg/index.js"), "x").unwrap();
    Fixture {
        archive: root.join("backup.bpfs"),
        _dir: dir,
        src,
        root,
    }
}

/// Every regular file under `dir`, relative, with its contents.
fn snapshot_of(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    fn walk(base: &Path, dir: &Path, out: &mut Vec<(PathBuf, Vec<u8>)>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(base, &path, out);
            } else {
                let rel = path.strip_prefix(base).unwrap().to_path_buf();
                out.push((rel, fs::read(&path).unwrap()));
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out.sort();
    out
}

fn ls_lines(archive: &Path, extra: &[&str]) -> Vec<String> {
    let mut args: Vec<&dyn AsRef<std::ffi::OsStr>> = vec![&"ls", &archive];
    for a in extra {
        args.push(a);
    }
    ok(bpfs(&args))
        .lines()
        .map(|l| l.replace('\\', "/"))
        .collect()
}

#[test]
fn pack_list_extract_and_verify_roundtrip() {
    let f = fixture();
    let out = ok(bpfs(&[&"pack", &f.src, &f.archive, &"--final-hash"]));
    assert!(out.contains("wrote generation 0: 6 files"), "{out}");
    assert!(out.contains("integrity_hash: "), "{out}");

    let listed = ls_lines(&f.archive, &[]);
    assert_eq!(
        listed,
        [
            "data.bin",
            "docs/a.md",
            "docs/copy-of-a.md",
            "docs/notes/b.md",
            "node_modules/pkg/index.js",
            "readme.txt"
        ]
    );
    let tree = ls_lines(&f.archive, &["--tree"]);
    assert!(tree.contains(&"    b.md".to_string()), "{tree:?}");

    let dest = f.root.join("restored");
    let out = ok(bpfs(&[&"extract", &f.archive, &dest]));
    assert!(out.contains("extracted 6 file(s)"), "{out}");
    assert_eq!(snapshot_of(&dest), snapshot_of(&f.src));

    let out = ok(bpfs(&[&"verify", &f.archive, &"--deep"]));
    assert!(
        out.starts_with("OK: 1 generation(s) verified (deep)"),
        "{out}"
    );
}

#[test]
fn empty_directories_are_restored() {
    let f = fixture();
    ok(bpfs(&[&"pack", &f.src, &f.archive]));
    let dest = f.root.join("restored");
    ok(bpfs(&[&"extract", &f.archive, &dest]));
    assert!(dest.join("empty").is_dir());
}

#[test]
fn every_codec_roundtrips() {
    for codec in ["zstd", "brotli", "none"] {
        let f = fixture();
        ok(bpfs(&[
            &"pack",
            &f.src,
            &f.archive,
            &"--compression",
            &codec,
        ]));
        let dest = f.root.join("restored");
        ok(bpfs(&[&"extract", &f.archive, &dest]));
        assert_eq!(snapshot_of(&dest), snapshot_of(&f.src), "codec {codec}");
        ok(bpfs(&[&"verify", &f.archive, &"--deep"]));
    }
}

#[test]
fn excludes_leave_out_matching_paths() {
    let f = fixture();
    let patterns = f.root.join("ignore.txt");
    fs::write(&patterns, "# comment\n*.bin\n").unwrap();
    ok(bpfs(&[
        &"pack",
        &f.src,
        &f.archive,
        &"--exclude",
        &"node_modules/",
        &"--exclude-from",
        &patterns,
    ]));
    let listed = ls_lines(&f.archive, &[]);
    assert_eq!(
        listed,
        [
            "docs/a.md",
            "docs/copy-of-a.md",
            "docs/notes/b.md",
            "readme.txt"
        ]
    );
}

#[test]
fn appending_keeps_older_snapshots_restorable() {
    let f = fixture();
    ok(bpfs(&[&"pack", &f.src, &f.archive]));
    let first = snapshot_of(&f.src);

    fs::write(f.src.join("readme.txt"), "changed\n").unwrap();
    fs::write(f.src.join("new.txt"), "new\n").unwrap();
    fs::remove_file(f.src.join("docs/a.md")).unwrap();
    let out = ok(bpfs(&[&"pack", &f.src, &f.archive]));
    assert!(out.contains("wrote generation 1:"), "{out}");

    let table = ok(bpfs(&[&"snapshots", &f.archive]));
    let rows: Vec<&str> = table.lines().skip(1).collect();
    assert_eq!(rows.len(), 2, "{table}");
    assert!(rows[0].trim_start().starts_with("1 "), "{table}");
    assert!(rows[1].trim_start().starts_with("2 "), "{table}");

    let old = f.root.join("old");
    ok(bpfs(&[&"extract", &f.archive, &old, &"--snapshot", &"1"]));
    assert_eq!(snapshot_of(&old), first);

    let latest = f.root.join("latest");
    ok(bpfs(&[&"extract", &f.archive, &latest]));
    assert_eq!(snapshot_of(&latest), snapshot_of(&f.src));

    assert!(ls_lines(&f.archive, &["--snapshot", "1"]).contains(&"docs/a.md".to_string()));
    assert!(!ls_lines(&f.archive, &[]).contains(&"docs/a.md".to_string()));
    fails(bpfs(&[&"ls", &f.archive, &"--snapshot", &"3"]));
    fails(bpfs(&[&"ls", &f.archive, &"--snapshot", &"0"]));

    let out = ok(bpfs(&[&"verify", &f.archive, &"--deep"]));
    assert!(out.starts_with("OK: 2 generation(s)"), "{out}");
}

#[test]
fn extract_selected_paths_only() {
    let f = fixture();
    ok(bpfs(&[&"pack", &f.src, &f.archive]));
    let dest = f.root.join("restored");
    let out = ok(bpfs(&[
        &"extract",
        &f.archive,
        &dest,
        &"--path",
        &"docs/notes",
        &"readme.txt",
    ]));
    assert!(out.contains("extracted 2 file(s)"), "{out}");
    let got: Vec<PathBuf> = snapshot_of(&dest).into_iter().map(|(p, _)| p).collect();
    assert_eq!(got, [Path::new("docs/notes/b.md"), Path::new("readme.txt")]);
}

#[test]
fn extract_refuses_to_overwrite_unless_asked() {
    let f = fixture();
    ok(bpfs(&[&"pack", &f.src, &f.archive]));
    let dest = f.root.join("restored");
    fs::create_dir_all(&dest).unwrap();
    fs::write(dest.join("readme.txt"), "local edit").unwrap();

    let err = fails(bpfs(&[&"extract", &f.archive, &dest]));
    assert!(err.contains("--overwrite"), "{err}");
    assert_eq!(fs::read(dest.join("readme.txt")).unwrap(), b"local edit");

    ok(bpfs(&[&"extract", &f.archive, &dest, &"--overwrite"]));
    assert_eq!(snapshot_of(&dest), snapshot_of(&f.src));
}

#[test]
fn signed_archives_verify_only_with_the_right_key() {
    let f = fixture();
    let key = f.root.join("key");
    let out = ok(bpfs(&[&"keygen", &key]));
    let public_hex = out.lines().last().unwrap().trim().to_string();
    assert_eq!(public_hex.len(), 64);
    let public = f.root.join("key.pub");
    assert_eq!(fs::read_to_string(&public).unwrap().trim(), public_hex);
    fails(bpfs(&[&"keygen", &key]));

    ok(bpfs(&[&"pack", &f.src, &f.archive, &"--sign-key", &key]));
    let out = ok(bpfs(&[&"verify", &f.archive, &"--public-key", &public]));
    assert!(out.contains("all signed by the given key"), "{out}");
    ok(bpfs(&[&"verify", &f.archive, &"--public-key", &public_hex]));
    let out = ok(bpfs(&[&"verify", &f.archive]));
    assert!(out.contains("1 of 1 signed"), "{out}");
    assert!(ok(bpfs(&[&"snapshots", &f.archive])).contains("yes"));

    let other = f.root.join("other");
    ok(bpfs(&[&"keygen", &other]));
    let other_pub = f.root.join("other.pub");
    fails(bpfs(&[&"verify", &f.archive, &"--public-key", &other_pub]));

    // An unsigned snapshot on top breaks the "all signed" guarantee.
    let out = bpfs(&[&"pack", &f.src, &f.archive]);
    let warning = String::from_utf8_lossy(&out.stderr).into_owned();
    ok(out);
    assert!(
        warning.contains("signed but this one will not be"),
        "{warning}"
    );
    fails(bpfs(&[&"verify", &f.archive, &"--public-key", &public]));
}

/// Signs with an OpenSSH key through the real `ssh-keygen`, when installed.
#[test]
fn ssh_keys_sign_and_verify() {
    let f = fixture();
    let key = f.root.join("id_ed25519");
    let made = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-C", "test", "-f"])
        .arg(&key)
        .output();
    if !made.is_ok_and(|o| o.status.success()) {
        eprintln!("ssh-keygen not available; skipping");
        return;
    }
    let public = f.root.join("id_ed25519.pub");

    let out = ok(bpfs(&[&"public-key", &key]));
    assert!(out.starts_with("ssh-ed25519 "), "{out}");

    ok(bpfs(&[&"pack", &f.src, &f.archive, &"--sign-key", &key]));
    let out = ok(bpfs(&[&"verify", &f.archive, &"--public-key", &public]));
    assert!(out.contains("all signed by the given key"), "{out}");
    let line = fs::read_to_string(&public).unwrap();
    ok(bpfs(&[
        &"verify",
        &f.archive,
        &"--public-key",
        &line.trim(),
    ]));

    // A bpfs key does not verify an SSH signature, and the other way round.
    let file_key = f.root.join("filekey");
    ok(bpfs(&[&"keygen", &file_key]));
    fails(bpfs(&[
        &"verify",
        &f.archive,
        &"--public-key",
        &f.root.join("filekey.pub"),
    ]));

    // Switching keys warns, and the archive no longer verifies with either.
    let out = bpfs(&[&"pack", &f.src, &f.archive, &"--sign-key", &file_key]);
    let warning = String::from_utf8_lossy(&out.stderr).into_owned();
    ok(out);
    assert!(warning.contains("signed with a different key"), "{warning}");
    fails(bpfs(&[&"verify", &f.archive, &"--public-key", &public]));
}

#[test]
fn unknown_signing_keys_fail_before_packing() {
    let f = fixture();
    let junk = f.root.join("junk");
    fs::write(&junk, "not a key").unwrap();
    let err = fails(bpfs(&[&"pack", &f.src, &f.archive, &"--sign-key", &junk]));
    assert!(err.contains("not a bpfs key file"), "{err}");
    assert!(!f.archive.exists());
}

#[cfg(unix)]
#[test]
fn private_keys_are_owner_only() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempdir().unwrap();
    let key = dir.path().join("key");
    ok(bpfs(&[&"keygen", &key]));
    let mode = fs::metadata(&key).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[test]
fn verify_detects_tampered_content() {
    let f = fixture();
    let marker = b"MARKER-0123456789-abcdefghijklmnopqrstuvwxyz";
    fs::write(f.src.join("marker.txt"), marker).unwrap();
    ok(bpfs(&[
        &"pack",
        &f.src,
        &f.archive,
        &"--compression",
        &"none",
    ]));

    let mut bytes = fs::read(&f.archive).unwrap();
    let at = bytes
        .windows(marker.len())
        .position(|w| w == marker)
        .expect("stored file content not found in archive");
    bytes[at] ^= 0xff;
    fs::write(&f.archive, &bytes).unwrap();

    fails(bpfs(&[&"verify", &f.archive, &"--deep"]));
}

#[test]
fn bad_input_fails_cleanly() {
    let dir = tempdir().unwrap();
    let missing = dir.path().join("missing.bpfs");
    for cmd in ["ls", "snapshots", "verify"] {
        let err = fails(bpfs(&[&cmd, &missing]));
        assert!(err.contains("opening"), "{cmd}: {err}");
    }

    let garbage = dir.path().join("garbage.bpfs");
    fs::write(&garbage, b"definitely not an archive").unwrap();
    fails(bpfs(&[&"ls", &garbage]));
    fails(bpfs(&[&"verify", &garbage]));

    let not_a_dir = dir.path().join("file.txt");
    fs::write(&not_a_dir, b"x").unwrap();
    fails(bpfs(&[&"pack", &not_a_dir, &dir.path().join("out.bpfs")]));
    assert!(!dir.path().join("out.bpfs").exists());
}

#[test]
fn version_flag_reports_the_package_version() {
    let out = ok(bpfs(&[&"--version"]));
    assert_eq!(out.trim(), format!("bpfs {}", env!("CARGO_PKG_VERSION")));
}
