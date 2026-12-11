//! Paths to leave out of a backup: gitignore-style patterns, plus exact
//! paths (such as the archive being written, when it is inside the source).

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use ignore::gitignore::{Gitignore, GitignoreBuilder};

/// Matches archive-relative paths (the source folder itself is the empty
/// path, and is never excluded).
#[derive(Clone, Debug)]
pub struct ExcludeRules {
    patterns: Gitignore,
    exact: HashSet<PathBuf>,
}

impl Default for ExcludeRules {
    fn default() -> Self {
        Self {
            patterns: Gitignore::empty(),
            exact: HashSet::new(),
        }
    }
}

impl ExcludeRules {
    /// Builds rules from gitignore-syntax `patterns` and the lines of
    /// `files`. All patterns are relative to the source folder: `*.tmp`
    /// matches at any depth, `/build` only at the top, `cache/` only
    /// directories, and `!keep.tmp` re-includes a path.
    pub fn new(patterns: &[String], files: &[PathBuf]) -> Result<Self> {
        let mut builder = GitignoreBuilder::new("");
        for file in files {
            if let Some(err) = builder.add(file) {
                return Err(err).with_context(|| format!("reading {}", file.display()));
            }
        }
        for pattern in patterns {
            builder
                .add_line(None, pattern)
                .with_context(|| format!("invalid exclude pattern {pattern:?}"))?;
        }
        Ok(Self {
            patterns: builder.build().context("building exclude rules")?,
            exact: HashSet::new(),
        })
    }

    /// Also excludes exactly this archive-relative path.
    pub fn exclude_path(&mut self, archive_path: PathBuf) {
        self.exact.insert(archive_path);
    }

    pub fn is_empty(&self) -> bool {
        self.patterns.is_empty() && self.exact.is_empty()
    }

    /// Whether `archive_path` should be skipped. Callers walk top-down and do
    /// not descend into excluded directories, which gives gitignore's rule
    /// that nothing inside an excluded directory can be re-included.
    pub fn is_excluded(&self, archive_path: &Path, is_dir: bool) -> bool {
        if archive_path.as_os_str().is_empty() {
            return false;
        }
        self.exact.contains(archive_path) || self.patterns.matched(archive_path, is_dir).is_ignore()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(patterns: &[&str]) -> ExcludeRules {
        let patterns: Vec<String> = patterns.iter().map(|p| p.to_string()).collect();
        ExcludeRules::new(&patterns, &[]).unwrap()
    }

    #[test]
    fn gitignore_semantics() {
        let r = rules(&["*.tmp", "/build", "cache/", "!keep.tmp"]);
        let ex = |p: &str, dir| r.is_excluded(Path::new(p), dir);
        assert!(ex("a.tmp", false));
        assert!(ex("deep/er/a.tmp", false));
        assert!(!ex("keep.tmp", false));
        assert!(ex("build", true));
        assert!(!ex("src/build", true));
        assert!(ex("x/cache", true));
        assert!(!ex("x/cache", false)); // a file named cache
        assert!(!ex("src/main.rs", false));
        assert!(!ex("", true)); // the root itself
    }

    #[test]
    fn exact_paths() {
        let mut r = ExcludeRules::default();
        assert!(r.is_empty());
        r.exclude_path(PathBuf::from("out/backup.bpfs"));
        assert!(r.is_excluded(Path::new("out/backup.bpfs"), false));
        assert!(!r.is_excluded(Path::new("out/other.bpfs"), false));
    }

    #[test]
    fn patterns_from_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("excludes");
        std::fs::write(&file, "# comment\nnode_modules/\n\n*.log\n").unwrap();
        let r = ExcludeRules::new(&[], &[file]).unwrap();
        assert!(r.is_excluded(Path::new("web/node_modules"), true));
        assert!(r.is_excluded(Path::new("x.log"), false));
        assert!(!r.is_excluded(Path::new("x.txt"), false));
    }

    #[test]
    fn missing_file_is_an_error() {
        assert!(ExcludeRules::new(&[], &[PathBuf::from("/nonexistent/excludes")]).is_err());
    }
}
