mod api;
mod assets;
mod manager;
mod pty;
mod workspace;

use crate::api::AppState;
use crate::manager::JobManager;
use crate::pty::PtyManager;
use anyhow::{bail, Result};
use axum::Router;
use burl_runner_local::LocalWorktreeRunner;
use burl_store::SqliteStore;
use clap::{Parser, Subcommand};
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use tower_http::cors::{Any, CorsLayer};
use tower_http::trace::TraceLayer;
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(
    name = "burl",
    version,
    about = "Burl — Rust web IDE for long-running agentic coding jobs"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Start the Burl server and embedded web UI
    Serve(ServeArgs),
}

#[derive(Parser, Clone)]
struct ServeArgs {
    /// Host IP to bind to
    #[arg(long, env = "BURL_HOST", default_value = "127.0.0.1")]
    host: IpAddr,

    /// Port to listen on
    #[arg(short, long, env = "BURL_PORT", default_value_t = 3080)]
    port: u16,

    /// Directory for SQLite state and git worktrees
    #[arg(long, env = "BURL_DATA_DIR", default_value = ".burl-data")]
    data_dir: PathBuf,

    /// Default repository path pre-filled in the UI
    #[arg(long, env = "BURL_DEFAULT_REPO")]
    default_repo: Option<PathBuf>,

    /// Bearer token required to access the API and WebSocket streams
    #[arg(long, env = "BURL_TOKEN")]
    token: Option<String>,

    /// Allow binding to a non-loopback address without --token (only use behind trusted auth proxy)
    #[arg(long, env = "BURL_ALLOW_INSECURE_NO_AUTH", default_value_t = false)]
    allow_insecure_no_auth: bool,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| {
            EnvFilter::new("burl_server=info,burl_runner_local=info,tower_http=info")
        }))
        .init();

    let cli = Cli::parse();
    let args = match cli.command {
        Some(Commands::Serve(a)) => a,
        None => ServeArgs::parse_from(["serve"]),
    };

    run_server(args).await
}

async fn run_server(args: ServeArgs) -> Result<()> {
    let token = args
        .token
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty());

    if !args.host.is_loopback() && token.is_none() && !args.allow_insecure_no_auth {
        bail!(
            "Refusing to bind to non-loopback address {} without --token (or BURL_TOKEN). Pass --allow-insecure-no-auth only behind a trusted auth proxy.",
            args.host
        );
    }

    if token.is_none() && !args.host.is_loopback() {
        warn!(
            "Running without authentication on non-loopback address {}",
            args.host
        );
    }

    std::fs::create_dir_all(&args.data_dir)?;
    let db_path = args.data_dir.join("burl.db");
    let worktrees_dir = args.data_dir.join("worktrees");

    let store = SqliteStore::connect(&db_path).await?;
    let interrupted = store.mark_interrupted_jobs().await?;
    if !interrupted.is_empty() {
        warn!(
            count = interrupted.len(),
            "marked active local jobs from previous server run as interrupted"
        );
    }

    let runner = Arc::new(LocalWorktreeRunner::new(worktrees_dir)?);
    let default_repo = match args.default_repo {
        Some(p) => p,
        None => std::env::current_dir()?,
    };

    let pty = PtyManager::new();
    let manager = JobManager::new(store, runner, default_repo.clone(), Arc::clone(&pty));
    let state = AppState {
        manager,
        pty,
        auth_token: token.clone(),
    };

    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods(Any)
        .allow_headers(Any);

    let app = Router::new()
        .nest("/api/v1", api::router(state))
        .fallback(assets::static_handler)
        .layer(cors)
        .layer(TraceLayer::new_for_http());

    let addr = SocketAddr::new(args.host, args.port);
    let listener = tokio::net::TcpListener::bind(addr).await?;

    info!("Burl server listening on http://{addr}");
    info!("Default repository path: {}", default_repo.display());
    info!("Data directory: {}", args.data_dir.display());
    if token.is_some() {
        info!("Authentication: Bearer token enabled");
    } else {
        info!("Authentication: disabled (loopback dev mode)");
    }

    axum::serve(listener, app).await?;
    Ok(())
}
