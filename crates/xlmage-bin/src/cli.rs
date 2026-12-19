//! Clap CLI argument definitions for the `xlmage` single binary.

use std::path::PathBuf;

use clap::{Parser, Subcommand, ValueEnum};
use xlmage_shared::ImageVisibility;

#[derive(Debug, Parser)]
#[command(
    name = "xlmage",
    version,
    about = "xlmage image hosting server and CLI"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Run the HTTP server, SSR pages, media gateway, and background workers.
    Serve {
        /// Optional path to `xlmage.toml` (overridden by `XLMAGE__*` environment variables).
        #[arg(short, long)]
        config: Option<PathBuf>,
    },
    /// Generate a default `xlmage.toml` with a random 256-bit `master_key` (mode 0600 on Unix).
    Init {
        /// Target config file path (defaults to `xlmage.toml`).
        #[arg(short, long)]
        config: Option<PathBuf>,
        /// Output config file path (takes precedence over `--config`).
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Overwrite an existing configuration file.
        #[arg(short, long)]
        force: bool,
    },
    /// Connect to the configured database, apply embedded migrations, and exit.
    Migrate {
        /// Optional path to `xlmage.toml` (overridden by `XLMAGE__*` environment variables).
        #[arg(short, long)]
        config: Option<PathBuf>,
    },
    /// Upload one or more images via HTTP API (Typora contract: URLs only on stdout).
    Upload {
        /// Server base URL (e.g. `https://img.example.com`). Overrides `XLMAGE_SERVER_URL` and config.
        #[arg(long)]
        endpoint: Option<String>,
        /// API token (note: prefer `--token-env` to avoid exposing secrets in process listings).
        #[arg(long)]
        token: Option<String>,
        /// Environment variable name holding the API token.
        #[arg(long, default_value = "XLMAGE_TOKEN")]
        token_env: String,
        /// Optional path to `cli.toml` or `xlmage.toml` for fallback endpoint/token settings.
        #[arg(short, long)]
        config: Option<PathBuf>,
        /// Uploaded image visibility.
        #[arg(long, value_enum)]
        visibility: Option<UploadVisibility>,
        /// Optional expiration TTL in seconds.
        #[arg(long)]
        ttl: Option<u64>,
        /// Optional target album short ID.
        #[arg(long)]
        album: Option<String>,
        /// Local image file paths to upload in order.
        #[arg(required = true)]
        paths: Vec<PathBuf>,
    },
    /// Generate a random 32-byte Base64 `master_key` compatible with `SecretBox`.
    Keygen,
    /// Probe an HTTP readiness/health endpoint (exits 0 on 2xx, 1 otherwise).
    Healthcheck {
        /// Probe URL to send a GET request to.
        #[arg(long, default_value = "http://127.0.0.1:8080/readyz")]
        url: String,
        /// Request timeout in seconds.
        #[arg(long, default_value_t = 5)]
        timeout_secs: u64,
    },
    /// Print version, compiled database/storage features, and MSRV.
    Info,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum UploadVisibility {
    Public,
    Private,
}

impl UploadVisibility {
    pub const fn as_image_visibility(self) -> ImageVisibility {
        match self {
            Self::Public => ImageVisibility::Public,
            Self::Private => ImageVisibility::Private,
        }
    }
}
