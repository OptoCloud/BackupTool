#!/usr/bin/env bash
# Sets the release version everywhere it is recorded:
#   Cargo.toml [workspace.package] version (every crate inherits it, and the
#   Tauri app falls back to it because tauri.conf.json has no version),
#   crates/gui/frontend/package.json, and Cargo.lock.
#
# Usage: scripts/set-version.sh 1.2.3
set -euo pipefail

version="${1:-}"
if [[ ! "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]]; then
  echo "usage: $0 <semver, e.g. 1.2.3>" >&2
  exit 2
fi

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"

# Only the version line inside [workspace.package].
awk -v v="$version" '
  /^\[/ { section = $0 }
  section == "[workspace.package]" && /^version = / { $0 = "version = \"" v "\""; done = 1 }
  { print }
  END { if (!done) { print "no version in [workspace.package]" > "/dev/stderr"; exit 1 } }
' Cargo.toml > Cargo.toml.tmp
mv Cargo.toml.tmp Cargo.toml

pkg=crates/gui/frontend/package.json
sed -E -i.bak "0,/^  \"version\": \"[^\"]*\",$/s//  \"version\": \"$version\",/" "$pkg"
rm -f "$pkg.bak"
grep -q "^  \"version\": \"$version\",$" "$pkg" || { echo "failed to set version in $pkg" >&2; exit 1; }

# Refresh the workspace members' entries in Cargo.lock only.
cargo update --workspace --quiet

echo "version set to $version"
