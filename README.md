# backuptool

A backup tool built around **BPFS**, a custom archive format. It includes a command-line tool and a desktop GUI.

## Features

- Deduplicates identical files so each unique blob is stored once.
- Groups similar files together before compressing them, which improves the compression ratio.
- Compresses data in 64 MB blocks on all CPU cores with Zstandard (default) or Brotli, so memory use stays bounded and restoring a file only decompresses the blocks it needs.
- Stores already-compressed or high-entropy data (images, video, archives) without compressing it again.
- Uses generational archives. Each generation has its own string table, and its SHA-256 hash links it to the previous one. Generations can optionally be signed with Ed25519.
- Stores file names exactly, including names that are not valid UTF-8.
- Stores symbolic links as links (with their target, even if it is missing) and restores them after all files. Restores never write through an existing symlink.
- Verifies archives: by default it checks every section hash and the generation hash chain, and `--deep` also re-hashes every blob's content.

## Repository layout

| Path                  | Description                                                         |
| --------------------- | ------------------------------------------------------------------- |
| `crates/bpfs-core`    | Shared types, format constants, signing, sorting                    |
| `crates/bpfs-pack`    | Scans directories, deduplicates, writes archives                    |
| `crates/bpfs-read`    | Parses, verifies, and extracts archives                             |
| `crates/bpfs-cli`     | Command-line interface                                              |
| `crates/gui/frontend` | Desktop GUI (Tauri 2 + SvelteKit)                                   |
| `imhex.pattern`       | [ImHex](https://imhex.werwolv.net/) pattern for inspecting archives |

## Building

Requires a stable Rust toolchain (pinned via `rust-toolchain.toml`).

```sh
cargo build --release -p bpfs-cli
cargo test --workspace --exclude backuptool
```

### GUI

Requires Node.js, [pnpm](https://pnpm.io/), and the [Tauri system dependencies](https://tauri.app/start/prerequisites/) for your platform.

```sh
cd crates/gui/frontend
pnpm install
pnpm tauri dev      # run in development
pnpm tauri build    # produce installers
```

## CLI usage

```sh
bpfs-cli pack <SRC> <OUT> [--final-hash] [--compression zstd|brotli|none] [--sign-key <FILE>]
             [--exclude <PATTERN>...] [--exclude-from <FILE>...]
bpfs-cli snapshots <ARCHIVE>
bpfs-cli ls <ARCHIVE> [--tree] [--snapshot <N>]
bpfs-cli extract <ARCHIVE> <DEST> [--snapshot <N>] [--path <PATH>...] [--overwrite]
bpfs-cli verify <ARCHIVE> [--deep] [--public-key <KEY>]
bpfs-cli keygen <OUT>
```

`snapshots` lists every snapshot with its date, file count, size and how much new data it added. `ls` and `extract` use the latest snapshot unless `--snapshot` picks another (numbered from 1). In the GUI, Browse and Restore have the same snapshot picker.

### Excluding files

`--exclude` takes a pattern in .gitignore syntax, relative to `SRC`, and can be repeated: `node_modules/` skips every folder of that name, `*.tmp` skips matching files anywhere, `/build` only matches at the top level, and `!keep.tmp` re-includes a file. `--exclude-from` reads patterns from a file in .gitignore format. Nothing inside an excluded folder is visited. An archive written inside `SRC` is always left out. The GUI has the same patterns under Exclude.

### Signing

`bpfs-cli keygen backup.key` writes a private key to `backup.key` (readable only by you on Unix) and its public key to `backup.key.pub`. Both are 64 hex characters.

Pass `--sign-key backup.key` to `pack` to sign each new snapshot. `verify --public-key backup.key.pub` (or the hex key itself) then requires every snapshot in the archive to carry a valid signature from that key, so an unsigned or re-signed snapshot added later fails the check. Without `--public-key`, `verify` only reports how many snapshots are signed.

## Contributing and releases

Work happens on the `develop` branch; `master` only holds released code. Commits need a Conventional Commits prefix (`feat:`, `fix:`, ...). See [RELEASING.md](RELEASING.md) for the branch model, commit conventions and how a release is made.

## License

Licensed under the [GNU General Public License v3.0 or later](LICENSE).
