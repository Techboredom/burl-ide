mod api;
mod assets;
mod manager;
mod notify;
mod pty;
mod redact;
mod workspace;

use crate::api::AppState;
use crate::manager::{JobManager, JobManagerConfig};
use crate::notify::{NotificationConfig, Notifier};
use crate::pty::PtyManager;
use crate::redact::SecretRedactor;
use anyhow::{bail, Result};
use axum::extract::Request;
use axum::http::{header, HeaderValue, Method};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::Router;
use burl_core::JobRunner;
use burl_runner_k8s::{K8sPodRunner, K8sRunnerConfig};
use burl_runner_local::LocalWorktreeRunner;
use burl_store::JobStore;
use clap::{Parser, Subcommand, ValueEnum};
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use tower_http::cors::{AllowOrigin, CorsLayer};
use tower_http::trace::TraceLayer;
use tracing::{info, info_span, warn};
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum RunnerMode {
    Local,
    K8s,
}

#[derive(Parser, Clone)]
struct ServeArgs {
    /// Host IP to bind to
    #[arg(long, env = "BURL_HOST", default_value = "127.0.0.1")]
    host: IpAddr,

    /// Port to listen on
    #[arg(short, long, env = "BURL_PORT", default_value_t = 3080)]
    port: u16,

    /// Directory for SQLite state and local git worktrees
    #[arg(long, env = "BURL_DATA_DIR", default_value = ".burl-data")]
    data_dir: PathBuf,

    /// Optional PostgreSQL connection URL (e.g. postgres://user:pass@host/burl) for stateless/HA mode.
    /// Defaults to embedded SQLite WAL at <data-dir>/burl.db.
    #[arg(long, env = "BURL_DATABASE_URL")]
    database_url: Option<String>,

    /// Execution runner backend: `local` (git worktrees) or `k8s` (Kubernetes Pods)
    #[arg(long, env = "BURL_RUNNER", value_enum, default_value_t = RunnerMode::Local)]
    runner: RunnerMode,

    /// Default repository path or git URL pre-filled in the UI
    #[arg(long, env = "BURL_DEFAULT_REPO")]
    default_repo: Option<PathBuf>,

    /// Optional comma-separated list of parent directories allowed as local `repo_path` targets
    #[arg(long, env = "BURL_ALLOWED_REPO_ROOTS", value_delimiter = ',')]
    allowed_repo_roots: Vec<PathBuf>,

    /// Bearer token required to access the API and WebSocket streams
    #[arg(long, env = "BURL_TOKEN")]
    token: Option<String>,

    /// Trusted identity HTTP header set by an auth proxy (e.g. Tailscale-User-Login, Cf-Access-Authenticated-User-Email)
    #[arg(long, env = "BURL_TRUSTED_AUTH_HEADER")]
    trusted_auth_header: Option<String>,

    /// Comma-separated proxy IP addresses allowed to supply `--trusted-auth-header`
    #[arg(
        long,
        env = "BURL_TRUSTED_PROXY_IPS",
        value_delimiter = ',',
        default_value = "127.0.0.1,::1"
    )]
    trusted_proxy_ips: Vec<IpAddr>,

    /// Optional comma-separated list of allowed cross-origin browser Origins (same-origin is always allowed)
    #[arg(long, env = "BURL_CORS_ALLOWED_ORIGINS", value_delimiter = ',')]
    cors_allowed_origins: Vec<String>,

    /// Allow binding to a non-loopback address without --token (only use behind trusted auth proxy)
    #[arg(long, env = "BURL_ALLOW_INSECURE_NO_AUTH", default_value_t = false)]
    allow_insecure_no_auth: bool,

    // --- Guardrails & Concurrency options ---
    /// Maximum number of concurrently executing jobs (excess jobs wait in queue; 0 = unlimited)
    #[arg(long, env = "BURL_MAX_CONCURRENT_JOBS", default_value_t = 4)]
    max_concurrent_jobs: usize,

    /// Optional default maximum turns per job when not explicitly set on job creation
    #[arg(long, env = "BURL_DEFAULT_MAX_TURNS")]
    default_max_turns: Option<u32>,

    /// Optional default maximum estimated cost (USD) per job when not explicitly set on job creation
    #[arg(long, env = "BURL_DEFAULT_MAX_COST_USD")]
    default_max_cost_usd: Option<f64>,

    // --- Kubernetes Runner options ---
    /// Kubernetes namespace for spawned agent Pods
    #[arg(long, env = "BURL_K8S_NAMESPACE", default_value = "default")]
    k8s_namespace: String,

    /// Container image for Kubernetes agent Pods
    #[arg(
        long,
        env = "BURL_K8S_IMAGE",
        default_value = "ghcr.io/burl-dev/burl-agent:latest"
    )]
    k8s_image: String,

    /// Optional ServiceAccount name attached to agent Pods
    #[arg(long, env = "BURL_K8S_SERVICE_ACCOUNT")]
    k8s_service_account: Option<String>,

    /// Optional Kubernetes Secret name injected via envFrom into agent Pods
    #[arg(long, env = "BURL_K8S_SECRET_NAME")]
    k8s_secret_name: Option<String>,

    /// Optional PVC name mounted at /workspace (with per-job subPath)
    #[arg(long, env = "BURL_K8S_PVC_NAME")]
    k8s_pvc_name: Option<String>,

    /// CPU request per agent Pod
    #[arg(long, env = "BURL_K8S_CPU_REQUEST", default_value = "250m")]
    k8s_cpu_request: String,

    /// CPU limit per agent Pod
    #[arg(long, env = "BURL_K8S_CPU_LIMIT", default_value = "2")]
    k8s_cpu_limit: String,

    /// Memory request per agent Pod
    #[arg(long, env = "BURL_K8S_MEMORY_REQUEST", default_value = "512Mi")]
    k8s_memory_request: String,

    /// Memory limit per agent Pod
    #[arg(long, env = "BURL_K8S_MEMORY_LIMIT", default_value = "4Gi")]
    k8s_memory_limit: String,

    // --- Outbound Notification options ---
    /// Generic JSON webhook URL fired on job completion and approval requests
    #[arg(long, env = "BURL_WEBHOOK_URL")]
    webhook_url: Option<String>,

    /// Optional shared secret sent in the `X-Burl-Webhook-Secret` header
    #[arg(long, env = "BURL_WEBHOOK_SECRET")]
    webhook_secret: Option<String>,

    /// Slack Incoming Webhook URL for rich job completion & approval alerts
    #[arg(long, env = "BURL_SLACK_WEBHOOK_URL")]
    slack_webhook_url: Option<String>,

    /// Public base URL of this Burl instance (used for links inside notifications)
    #[arg(long, env = "BURL_PUBLIC_URL")]
    public_url: Option<String>,
}

async fn security_headers_middleware(req: Request, next: Next) -> Response {
    let mut res = next.run(req).await;
    let headers = res.headers_mut();
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: https:; font-src 'self' data:; connect-src 'self' ws: wss:; frame-ancestors 'none'; base-uri 'self'; form-action 'self'",
        ),
    );
    res
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| {
            EnvFilter::new(
                "burl_server=info,burl_runner_local=info,burl_runner_k8s=info,tower_http=info",
            )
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
    let trusted_auth_header = args
        .trusted_auth_header
        .map(|h| h.trim().to_string())
        .filter(|h| !h.is_empty());

    let has_auth = token.is_some() || trusted_auth_header.is_some();
    if !args.host.is_loopback() && !has_auth && !args.allow_insecure_no_auth {
        bail!(
            "Refusing to bind to non-loopback address {} without --token (BURL_TOKEN) or --trusted-auth-header (BURL_TRUSTED_AUTH_HEADER). Pass --allow-insecure-no-auth only behind a trusted auth proxy.",
            args.host
        );
    }

    if !has_auth && !args.host.is_loopback() {
        warn!(
            "Running without authentication on non-loopback address {}",
            args.host
        );
    }

    let database_url_clean = args
        .database_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let store = match database_url_clean.as_deref() {
        Some(pg_url) => {
            info!("Connecting to PostgreSQL job store…");
            JobStore::connect_postgres(pg_url).await?
        }
        None => {
            std::fs::create_dir_all(&args.data_dir)?;
            let db_path = args.data_dir.join("burl.db");
            JobStore::connect_sqlite(&db_path).await?
        }
    };

    let (runner, runner_name): (Arc<dyn JobRunner>, &'static str) = match args.runner {
        RunnerMode::Local => {
            std::fs::create_dir_all(&args.data_dir)?;
            let worktrees_dir = args.data_dir.join("worktrees");
            (
                Arc::new(LocalWorktreeRunner::new(worktrees_dir)?),
                "local-worktree",
            )
        }
        RunnerMode::K8s => {
            let cfg = K8sRunnerConfig {
                namespace: args.k8s_namespace.clone(),
                image: args.k8s_image.clone(),
                service_account: args.k8s_service_account.clone(),
                secret_name: args.k8s_secret_name.clone(),
                pvc_name: args.k8s_pvc_name.clone(),
                cpu_request: args.k8s_cpu_request.clone(),
                cpu_limit: args.k8s_cpu_limit.clone(),
                memory_request: args.k8s_memory_request.clone(),
                memory_limit: args.k8s_memory_limit.clone(),
                ..Default::default()
            };
            info!(
                namespace = %cfg.namespace,
                image = %cfg.image,
                "initializing Kubernetes Pod runner"
            );
            (Arc::new(K8sPodRunner::try_default(cfg).await?), "k8s-pod")
        }
    };

    let recovered = runner.reconcile().await.unwrap_or_else(|e| {
        warn!(error = %e, "startup runner reconciliation failed");
        Vec::new()
    });
    let keep_active_ids: Vec<_> = recovered
        .iter()
        .filter(|r| r.still_running)
        .map(|r| r.job_id)
        .collect();
    if !keep_active_ids.is_empty() {
        info!(
            count = keep_active_ids.len(),
            "reconciled still-running cluster jobs on startup"
        );
    }

    let interrupted = store.mark_interrupted_jobs(&keep_active_ids).await?;
    if !interrupted.is_empty() {
        warn!(
            count = interrupted.len(),
            "marked stale active jobs from previous server run as interrupted"
        );
    }

    let default_repo = match args.default_repo {
        Some(p) => p,
        None => std::env::current_dir()?,
    };

    let webhook_url = args
        .webhook_url
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let webhook_secret = args
        .webhook_secret
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let slack_webhook_url = args
        .slack_webhook_url
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let public_url = args
        .public_url
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let runtime_secrets: Vec<String> = [
        token.clone(),
        webhook_secret.clone(),
        database_url_clean.clone(),
        slack_webhook_url.clone(),
    ]
    .into_iter()
    .flatten()
    .collect();
    let redactor = Arc::new(SecretRedactor::new(runtime_secrets));

    let notifier = Notifier::new(
        NotificationConfig {
            webhook_url,
            webhook_secret,
            slack_webhook_url,
            public_url: public_url.clone(),
        },
        Arc::clone(&redactor),
    );

    let allowed_repo_roots: Vec<PathBuf> = args
        .allowed_repo_roots
        .into_iter()
        .filter(|p| !p.as_os_str().is_empty())
        .collect();

    let mut allowed_origins: Vec<String> = args
        .cors_allowed_origins
        .into_iter()
        .map(|o| o.trim().trim_end_matches('/').to_string())
        .filter(|o| !o.is_empty())
        .collect();
    if let Some(pub_url) = &public_url {
        let trimmed = pub_url.trim().trim_end_matches('/').to_string();
        if !trimmed.is_empty() && !allowed_origins.contains(&trimmed) {
            allowed_origins.push(trimmed);
        }
    }

    let pty = PtyManager::new();
    let store_backend = store.backend_name();
    let notifications_enabled = notifier.is_enabled();
    let manager = JobManager::new(
        store,
        runner,
        Arc::clone(&pty),
        notifier,
        redactor,
        JobManagerConfig {
            runner_name,
            default_repo_path: default_repo.clone(),
            allowed_repo_roots,
            max_concurrent_jobs: args.max_concurrent_jobs,
            default_max_turns: args.default_max_turns,
            default_max_cost_usd: args.default_max_cost_usd,
        },
    );
    manager.start_cluster_sync();

    let state = AppState {
        manager,
        pty,
        auth_token: token.clone(),
        trusted_auth_header: trusted_auth_header.clone(),
        trusted_proxy_ips: Arc::new(args.trusted_proxy_ips.clone()),
        allowed_origins: Arc::new(allowed_origins.clone()),
        is_loopback_bind: args.host.is_loopback(),
    };

    // Log HTTP method & path ONLY (never query strings, so WebSocket `?token=` is never logged).
    let trace_layer = TraceLayer::new_for_http().make_span_with(|req: &Request<_>| {
        info_span!(
            "http",
            method = %req.method(),
            path = %req.uri().path(),
        )
    });

    let mut app = Router::new()
        .nest("/api/v1", api::router(state))
        .fallback(assets::static_handler)
        .layer(middleware::from_fn(security_headers_middleware))
        .layer(trace_layer);

    // Only attach explicit CORS headers when `--cors-allowed-origins` is configured (no wildcard `*`).
    let cors_header_vals: Vec<HeaderValue> = allowed_origins
        .iter()
        .filter_map(|o| HeaderValue::from_str(o).ok())
        .collect();
    if !cors_header_vals.is_empty() {
        let cors = CorsLayer::new()
            .allow_origin(AllowOrigin::list(cors_header_vals))
            .allow_methods([
                Method::GET,
                Method::POST,
                Method::PUT,
                Method::DELETE,
                Method::OPTIONS,
            ])
            .allow_headers([header::AUTHORIZATION, header::CONTENT_TYPE]);
        app = app.layer(cors);
    }

    let addr = SocketAddr::new(args.host, args.port);
    let listener = tokio::net::TcpListener::bind(addr).await?;

    info!("Burl server listening on http://{addr}");
    info!(
        "Runner: {runner_name} · Store: {store_backend} · Notifications: {notifications_enabled} · Max concurrency: {}",
        if args.max_concurrent_jobs == 0 {
            "unlimited".to_string()
        } else {
            args.max_concurrent_jobs.to_string()
        }
    );
    info!("Default repository path: {}", default_repo.display());
    if token.is_some() || trusted_auth_header.is_some() {
        info!(
            bearer = token.is_some(),
            trusted_header = ?trusted_auth_header,
            trusted_proxies = ?args.trusted_proxy_ips,
            "Authentication enabled"
        );
    } else {
        info!("Authentication: loopback same-origin mode (Host + Origin CSRF/DNS-rebinding guards active)");
    }

    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await?;
    Ok(())
}
