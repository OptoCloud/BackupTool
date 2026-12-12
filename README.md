# backuptool

A backup tool built around **BPFS**, a custom archive format. It includes a command-line tool and a desktop GUI.

## Features

- Deduplicates identical files so each unique blob is stored once.
- Groups similar files together before compressing them, which improves the compression ratio.
- Compresses data in 64 MB blocks on all CPU cores with Zstandard (default) or Brotli, so memory use stays bounded and restoring a file only decompresses the blocks it needs.
- Stores already-compressed or high-entropy data (images, video, archives) without compressing it again.
- Uses generational archives. Each generation has its own string table, and its SHA-256 hash links it to the previous one. Generations can optionally be signed: with a key file, a FIDO2 security key such as a YubiKey (no extra software needed), an SSH key or ssh-agent, or a key on a smart card or HSM through PKCS#11.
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

`pack --sign-key KEY` signs the new snapshot. `verify --public-key KEY` then requires every snapshot in the archive to carry a valid signature from that key, so an unsigned or re-signed snapshot added later fails the check. Without `--public-key`, `verify` only reports how many snapshots are signed. `pack` warns when a snapshot would break that: unsigned after signed ones, or signed with a different key.

`--sign-key` takes any of these:

| Key | Example | Notes |
| --- | --- | --- |
| A bpfs key file | `backup.key` | `bpfs-cli keygen backup.key` writes the private key (readable only by you on Unix) and `backup.key.pub`. Both are 64 hex characters. |
| An OpenSSH private key | `~/.ssh/id_ed25519` | Signed by `ssh-keygen -Y sign`, which asks for the passphrase. |
| A FIDO2 security key | `backup_sk` | A YubiKey, SoloKey, Nitrokey or any other FIDO2 key, used directly with no extra software. Set it up with `bpfs-cli fido2-enroll backup_sk` (or use a key made by `ssh-keygen -t ed25519-sk`). Touch the key when it blinks. |
| A key in ssh-agent | `~/.ssh/id_ed25519.pub` | The public key file (or the `ssh-ed25519 AAAA...` line). Works with ssh-agent, Pageant, 1Password, gpg-agent and others. |
| A PKCS#11 token | `pkcs11:token=...;id=%02` | YubiKey PIV, Nitrokey, smart cards and HSMs. Needs Yubico PIV Tool (ykcs11) or OpenSC. |

`bpfs-cli public-key KEY` prints the public key for any of them, in the form `verify --public-key` takes (hex, an OpenSSH public key line, or a PEM public key). `--public-key` also accepts a file holding one.

For a FIDO2 security key, `bpfs-cli fido2-enroll FILE` makes a new key on the plugged-in security key (touch it when it blinks) and writes `FILE` and `FILE.pub`. `FILE` holds no secret: it only lets the security key find its key again, so signing needs both. The files are OpenSSH security key files, so they also work with `ssh-keygen -Y sign` and `ssh-add`. Add `--algorithm ed25519` for an Ed25519 key (newer security keys) and `--require-pin` to need the security key's PIN for every signature.

The key is also stored on the security key (a resident key, like a passkey; security keys with a PIN ask for it once during setup), so an archive can be verified with nothing but the security key: `bpfs-cli verify ARCHIVE --security-key`. Every signature carries its signer's public key; the security key signs a fresh random challenge, and only a key from the archive that verifies it is trusted. Every snapshot must then be signed by that key. In the GUI, the **Security key** button next to Verify's "Signed by" field does the same. Pass `--no-resident` to `fido2-enroll` to keep the key off the security key and save a slot; verifying then needs `FILE.pub`. On Windows the system's own security key prompts appear, as they do for a browser. On Linux and macOS the PIN is asked for on the terminal when the security key has one (or read from `BPFS_FIDO2_PIN`); on Linux the user needs access to the device, which the udev rules from libfido2 or the key's vendor give.

For a PKCS#11 token, `bpfs-cli tokens` lists the keys on the plugged-in tokens with the URI to pass to `--sign-key`. It finds ykcs11 or OpenSC where they are usually installed; use `--module` (or `module-path=` in the URI, or `BPFS_PKCS11_MODULE`) otherwise. `pack` asks for the token PIN, or reads it from `BPFS_PKCS11_PIN`. Ed25519 keys (YubiKey 5.7 and later), ECDSA P-256 and ECDSA P-384 keys are supported. To set up a YubiKey PIV key:

```sh
ykman piv keys generate --algorithm ECCP256 9c pubkey.pem
ykman piv certificates generate --subject "CN=backuptool" 9c pubkey.pem
bpfs-cli tokens
```

The GUI has the same choices under Signing on the Back up page (Security key has a **Set up new** button that does what `fido2-enroll` does), and Verify on the Browse page takes a public key. The GUI cannot ask for an SSH key passphrase: load such keys into ssh-agent and choose their `.pub` file.

SSH signatures use the namespace `bpfs`, so they cannot be mistaken for a git commit or file signature made with the same key.

## Contributing and releases

All work goes to the `master` branch, directly or through a pull request. A release is made by pushing a `vX.Y.Z` tag, which builds every platform and publishes a GitHub release. See [RELEASING.md](RELEASING.md) for the steps.

## License

Licensed under the [GNU General Public License v3.0 or later](LICENSE).
