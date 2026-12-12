use anyhow::Result;
use bpfs_core::types::enums::CompressionType;
use clap::{Parser, Subcommand, ValueEnum};

mod cmd;

#[derive(Parser)]
#[command(name = "bpfs", version, about = "BPFS archive tool")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Clone, Copy, ValueEnum)]
enum Codec {
    Zstd,
    Brotli,
    None,
}

impl From<Codec> for CompressionType {
    fn from(c: Codec) -> Self {
        match c {
            Codec::Zstd => Self::Zstd,
            Codec::Brotli => Self::Brotli,
            Codec::None => Self::None,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
enum Fido2Alg {
    /// ECDSA P-256 (every FIDO2 key)
    Ecdsa,
    /// Ed25519
    Ed25519,
}

#[derive(Subcommand)]
enum Command {
    /// Back up SRC into the archive OUT (appends a snapshot if OUT exists)
    Pack {
        src: String,
        out: String,
        #[arg(long)]
        final_hash: bool,
        /// Compression for compressible files
        #[arg(long, value_enum, default_value_t = Codec::Zstd)]
        compression: Codec,
        /// Sign the new snapshot with KEY: a key file from `keygen`, a
        /// security key file from `fido2-enroll` (or ssh-keygen -t
        /// ed25519-sk), an OpenSSH private key, an OpenSSH public key whose
        /// private key is in ssh-agent, or a PKCS#11 URI (YubiKey PIV, smart
        /// cards; see `tokens`). A PIN is asked for when needed, or read
        /// from BPFS_FIDO2_PIN / BPFS_PKCS11_PIN
        #[arg(long, value_name = "KEY")]
        sign_key: Option<String>,
        /// Leave out paths matching this gitignore-style pattern, relative
        /// to SRC (repeatable), e.g. `node_modules/`, `*.tmp`, `/build`
        #[arg(long, value_name = "PATTERN")]
        exclude: Vec<String>,
        /// Read exclude patterns from this file, one per line, in
        /// .gitignore format (repeatable)
        #[arg(long, value_name = "FILE")]
        exclude_from: Vec<std::path::PathBuf>,
    },
    /// Create a signing key pair: OUT (private) and OUT.pub (public)
    Keygen { out: String },
    /// Print the public key of a signing key (anything --sign-key takes), for
    /// `verify --public-key`
    PublicKey {
        #[arg(value_name = "KEY")]
        key: String,
    },
    /// Make a new signing key on a FIDO2 security key (YubiKey, SoloKey,
    /// Nitrokey, ...): writes OUT, which only works together with that
    /// security key, and OUT.pub. Signing then asks for a touch
    Fido2Enroll {
        out: String,
        /// Kind of key; Ed25519 needs a newer security key
        #[arg(long, value_enum, default_value_t = Fido2Alg::Ecdsa)]
        algorithm: Fido2Alg,
        /// Also require the security key's PIN for every signature
        #[arg(long)]
        require_pin: bool,
        /// Don't store the key on the security key. Saves one of its
        /// credential slots, but `verify --security-key` then cannot find
        /// it: verifying needs OUT.pub instead
        #[arg(long)]
        no_resident: bool,
    },
    /// List the keys on plugged-in PKCS#11 tokens (YubiKey PIV, smart
    /// cards) with the URI to pass to --sign-key
    Tokens {
        /// PKCS#11 module to load (default: BPFS_PKCS11_MODULE, or ykcs11
        /// or OpenSC where they are usually installed)
        #[arg(long, value_name = "PATH")]
        module: Option<std::path::PathBuf>,
    },
    /// List the archive's snapshots, oldest first
    Snapshots { archive: String },
    /// List the files of a snapshot (the latest by default)
    Ls {
        archive: String,
        #[arg(long)]
        tree: bool,
        /// Snapshot number, from 1 (see `snapshots`)
        #[arg(long, value_name = "N")]
        snapshot: Option<usize>,
    },
    /// Restore a snapshot (the latest by default) into DEST
    Extract {
        archive: String,
        dest: String,
        /// Snapshot number, from 1 (see `snapshots`)
        #[arg(long, value_name = "N")]
        snapshot: Option<usize>,
        #[arg(long, value_name="PATH", num_args=1..)]
        path: Vec<String>,
        #[arg(long)]
        overwrite: bool,
    },
    Verify {
        archive: String,
        #[arg(long)]
        deep: bool,
        /// Require every snapshot to be signed by this public key: hex, an
        /// OpenSSH public key or a PEM public key, or a file holding one
        /// (see `public-key`)
        #[arg(long, value_name = "KEY", conflicts_with = "security_key")]
        public_key: Option<String>,
        /// Require every snapshot to be signed by a key stored on the
        /// plugged-in FIDO2 security key, with no key file: the security
        /// key proves it holds the key that signed the archive (touch it)
        #[arg(long)]
        security_key: bool,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Command::Pack {
            src,
            out,
            final_hash,
            compression,
            sign_key,
            exclude,
            exclude_from,
        } => cmd::pack::run(
            &src,
            &out,
            final_hash,
            compression.into(),
            sign_key.as_deref(),
            &exclude,
            &exclude_from,
        ),
        Command::Keygen { out } => cmd::keys::keygen(&out),
        Command::PublicKey { key } => cmd::keys::print_public_key(&key),
        Command::Fido2Enroll {
            out,
            algorithm,
            require_pin,
            no_resident,
        } => cmd::keys::fido2_enroll(
            &out,
            match algorithm {
                Fido2Alg::Ecdsa => bpfs_sign::fido2::Fido2Algorithm::EcdsaP256,
                Fido2Alg::Ed25519 => bpfs_sign::fido2::Fido2Algorithm::Ed25519,
            },
            require_pin,
            !no_resident,
        ),
        Command::Tokens { module } => cmd::keys::list_tokens(module.as_deref()),
        Command::Snapshots { archive } => cmd::snapshots::run(&archive),
        Command::Ls {
            archive,
            tree,
            snapshot,
        } => cmd::ls::run(&archive, tree, snapshot),
        Command::Extract {
            archive,
            dest,
            snapshot,
            path,
            overwrite,
        } => cmd::extract::run(&archive, &dest, snapshot, &path, overwrite),
        Command::Verify {
            archive,
            deep,
            public_key,
            security_key,
        } => cmd::verify::run(&archive, deep, public_key.as_deref(), security_key),
    }
}
