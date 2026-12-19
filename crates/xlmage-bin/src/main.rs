//! Single-binary CLI entry point for xlmage
//! (`serve`, `init`, `migrate`, `upload`, `keygen`, `healthcheck`, `info`).

#[cfg(target_env = "musl")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

mod cli;
mod healthcheck;
mod init_cmd;
mod upload;

use std::path::Path;
use std::process::ExitCode;

use clap::Parser;
use tracing_subscriber::EnvFilter;
use xlmage_core::security::generate_master_key_base64;
use xlmage_core::{AppConfig, Database, LogFormat};

use crate::cli::{Cli, Command};

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli.command).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("error: {msg}");
            ExitCode::FAILURE
        }
    }
}

async fn run(command: Command) -> Result<(), String> {
    match command {
        Command::Serve { config } => run_serve(config.as_deref()).await,
        Command::Init {
            config,
            output,
            force,
        } => {
            let path = init_cmd::resolve_init_path(config, output);
            init_cmd::run_init(&path, force)
        }
        Command::Migrate { config } => run_migrate(config.as_deref()).await,
        Command::Upload {
            endpoint,
            token,
            token_env,
            config,
            visibility,
            ttl,
            album,
            paths,
        } => {
            // Strictly keep DB, server, and tracing subscriber uninitialized on the upload path.
            upload::run_upload(upload::UploadOptions {
                endpoint,
                token,
                token_env,
                config,
                visibility: visibility.map(|v| v.as_image_visibility()),
                ttl,
                album,
                paths,
            })
            .await
        }
        Command::Keygen => {
            let key = generate_master_key_base64()
                .map_err(|e| format!("failed to generate master key: {e}"))?;
            println!("{}", key.as_str());
            Ok(())
        }
        Command::Healthcheck { url, timeout_secs } => {
            healthcheck::run_healthcheck(&url, timeout_secs).await
        }
        Command::Info => {
            println!("version={}", env!("CARGO_PKG_VERSION"));
            println!("db={:?}", xlmage_db::enabled_backends());
            println!("storage={:?}", xlmage_storage::enabled_drivers());
            println!("msrv={}", env!("CARGO_PKG_RUST_VERSION"));
            Ok(())
        }
    }
}

async fn run_serve(config_path: Option<&Path>) -> Result<(), String> {
    let config = AppConfig::load(config_path).map_err(|e| e.to_string())?;
    init_tracing(&config);
    xlmage_server::serve(config)
        .await
        .map_err(|e| e.to_string())
}

async fn run_migrate(config_path: Option<&Path>) -> Result<(), String> {
    let config = AppConfig::load(config_path).map_err(|e| e.to_string())?;
    init_tracing(&config);

    let db = xlmage_db::connect_from_config(&config.database)
        .await
        .map_err(|e| e.to_string())?;
    let backend = db.backend_name();
    let res = db.migrate().await;
    db.close().await;
    res.map_err(|e| e.to_string())?;

    println!("migrations applied successfully (backend={backend})");
    Ok(())
}

fn init_tracing(config: &AppConfig) {
    let filter = EnvFilter::try_from_default_env()
        .or_else(|_| EnvFilter::try_new(config.telemetry.log_level.trim()))
        .unwrap_or_else(|_| EnvFilter::new("info"));

    match config.telemetry.log_format {
        LogFormat::Json => {
            let _ = tracing_subscriber::fmt()
                .with_env_filter(filter)
                .with_writer(std::io::stderr)
                .json()
                .try_init();
        }
        LogFormat::Pretty => {
            let _ = tracing_subscriber::fmt()
                .with_env_filter(filter)
                .with_writer(std::io::stderr)
                .pretty()
                .try_init();
        }
    }
}
