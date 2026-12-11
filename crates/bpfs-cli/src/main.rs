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
            Codec::Zstd => CompressionType::Zstd,
            Codec::Brotli => CompressionType::Brotli,
            Codec::None => CompressionType::None,
        }
    }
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
        /// Sign the new snapshot with this private key file (see `keygen`)
        #[arg(long, value_name = "FILE")]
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
    Ls {
        archive: String,
        #[arg(long)]
        tree: bool,
    },
    Extract {
        archive: String,
        dest: String,
        #[arg(long, value_name="PATH", num_args=1..)]
        path: Vec<String>,
        #[arg(long)]
        overwrite: bool,
    },
    Verify {
        archive: String,
        #[arg(long)]
        deep: bool,
        /// Require every snapshot to be signed by this public key (a .pub
        /// file or the key in hex)
        #[arg(long, value_name = "KEY")]
        public_key: Option<String>,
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
        Command::Ls { archive, tree } => cmd::ls::run(&archive, tree),
        Command::Extract {
            archive,
            dest,
            path,
            overwrite,
        } => cmd::extract::run(&archive, &dest, &path, overwrite),
        Command::Verify {
            archive,
            deep,
            public_key,
        } => cmd::verify::run(&archive, deep, public_key.as_deref()),
    }
}
