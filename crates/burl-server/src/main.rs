mod api;
mod assets;
mod audit;
mod cli;
mod manager;
mod metrics;
mod notify;
mod pty;
mod ratelimit;
mod redact;
mod repos;
mod settings;
mod workspace;

use crate::api::AppState;
use crate::audit::{AuditService, AuditWebhookConfig};
use crate::manager::{JobManager, JobManagerConfig};
use crate::metrics::Metrics;
use crate::notify::{NotificationConfig, Notifier};
use crate::pty::PtyManager;
use crate::ratelimit::IpRateLimiter;
use crate::redact::SecretRedactor;
use crate::settings::{SecretBox, SettingsService};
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
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;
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
    /// Launch a new agentic coding job on a Burl server
    Run(cli::RunArgs),
    /// List jobs on a Burl server
    #[command(alias = "list")]
    Ls(cli::LsArgs),
    /// Fetch or live-stream (`-f`) logs & structured events for a job
    Logs(cli::LogsArgs),
    /// Cancel a queued or running job
    Cancel(cli::CancelArgs),
    /// Attach an interactive terminal to a job's PTY or Kubernetes Pod shell
    Attach(cli::AttachArgs),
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

    /// Optional encryption master key for stored Git credentials, provider API keys, and runtime secrets
    /// (defaults to an auto-generated 0600 key at `<data-dir>/.burl-master.key`)
    #[arg(long, env = "BURL_ENCRYPTION_KEY")]
    encryption_key: Option<String>,

    /// Trusted identity HTTP header set by an auth proxy (e.g. Tailscale-User-Login, Cf-Access-Authenticated-User-Email)
    #[arg(long, env = "BURL_TRUSTED_AUTH_HEADER")]
    trusted_auth_header: Option<String>,

    /// Comma-separated proxy IP addresses allowed to supply `--trusted-auth-header` and `X-Forwarded-For`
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

    // --- Retention, GC, Rate Limiting, Metrics & Shutdown options ---
    /// Optional retention window for completed/terminal jobs (e.g. `30d`, `7d`, `24h`, `90m`)
    #[arg(long, env = "BURL_MAX_JOB_AGE")]
    max_job_age: Option<String>,

    /// Optional independent retention window for audit ledger records (e.g. `90d`, `365d`).
    /// Audit trails survive job/worktree/Pod deletion until this window expires.
    #[arg(long, env = "BURL_MAX_AUDIT_AGE")]
    max_audit_age: Option<String>,

    /// Optional maximum number of retained terminal jobs (oldest pruned first)
    #[arg(long, env = "BURL_MAX_JOBS")]
    max_jobs: Option<usize>,

    /// Interval in seconds between background retention & orphaned worktree GC sweeps
    #[arg(long, env = "BURL_GC_INTERVAL_SECS", default_value_t = 300)]
    gc_interval_secs: u64,

    /// Per-IP API rate limit in requests per second (0 = disabled)
    #[arg(long, env = "BURL_RATE_LIMIT_RPS", default_value_t = 0.0)]
    rate_limit_rps: f64,

    /// Burst capacity for the per-IP API rate limiter
    #[arg(long, env = "BURL_RATE_LIMIT_BURST", default_value_t = 60)]
    rate_limit_burst: u32,

    /// Expose Prometheus `/metrics` without requiring auth (useful for in-cluster Prometheus scrapers)
    #[arg(long, env = "BURL_METRICS_PUBLIC", default_value_t = false)]
    metrics_public: bool,

    /// Graceful shutdown drain timeout in seconds on SIGTERM/SIGINT
    #[arg(long, env = "BURL_SHUTDOWN_GRACE_SECS", default_value_t = 15)]
    shutdown_grace_secs: u64,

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

    /// Optional mount path inside the burl-server Pod where the shared RWX workspaces PVC is mounted
    /// (enables file browsing, editing, and git diffs for completed K8s jobs after Pods exit)
    #[arg(long, env = "BURL_K8S_PVC_MOUNT_PATH")]
    k8s_pvc_mount_path: Option<PathBuf>,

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

    // --- Compliance Audit SIEM Webhook options ---
    /// Optional SIEM / compliance webhook URL receiving real-time JSON audit records
    #[arg(long, env = "BURL_AUDIT_WEBHOOK_URL")]
    audit_webhook_url: Option<String>,

    /// Optional shared secret sent in the `X-Burl-Audit-Secret` header for SIEM webhooks
    #[arg(long, env = "BURL_AUDIT_WEBHOOK_SECRET")]
    audit_webhook_secret: Option<String>,
}

/// Parses human-friendly retention durations such as `30d`, `12h`, `45m`, `3600s`, or plain seconds.
pub fn parse_duration_spec(raw: &str) -> Result<Duration> {
    let s = raw.trim();
    if s.is_empty() {
        bail!("duration cannot be empty");
    }

    let (num_part, multiplier): (&str, u64) = if let Some(v) = s.strip_suffix('d') {
        (v, 86_400)
    } else if let Some(v) = s.strip_suffix('h') {
        (v, 3_600)
    } else if let Some(v) = s.strip_suffix('m') {
        (v, 60)
    } else if let Some(v) = s.strip_suffix('s') {
        (v, 1)
    } else {
        (s, 1)
    };

    let amount: u64 = num_part.trim().parse().map_err(|_| {
        anyhow::anyhow!("invalid duration '{raw}': expected e.g. 30d, 24h, 90m, or 3600s")
    })?;
    if amount == 0 {
        bail!("duration '{raw}' must be greater than zero");
    }
    let total_secs = amount
        .checked_mul(multiplier)
        .ok_or_else(|| anyhow::anyhow!("duration '{raw}' overflows u64 seconds"))?;
    Ok(Duration::from_secs(total_secs))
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

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut sig) => {
                sig.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {
            info!("received SIGINT; initiating graceful shutdown");
        }
        _ = terminate => {
            info!("received SIGTERM; initiating graceful shutdown");
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Some(Commands::Run(a)) => cli::cmd_run(a).await,
        Some(Commands::Ls(a)) => cli::cmd_ls(a).await,
        Some(Commands::Logs(a)) => cli::cmd_logs(a).await,
        Some(Commands::Cancel(a)) => cli::cmd_cancel(a).await,
        Some(Commands::Attach(a)) => cli::cmd_attach(a).await,
        other => {
            tracing_subscriber::fmt()
                .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| {
                    EnvFilter::new(
                        "burl_server=info,burl_runner_local=info,burl_runner_k8s=info,tower_http=info",
                    )
                }))
                .init();
            let args = match other {
                Some(Commands::Serve(a)) => a,
                None => ServeArgs::parse_from(["serve"]),
                _ => unreachable!(),
            };
            run_server(args).await
        }
    }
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

    let max_job_age = match args
        .max_job_age
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => Some(parse_duration_spec(raw)?),
        None => None,
    };

    let max_audit_age = match args
        .max_audit_age
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => Some(parse_duration_spec(raw)?),
        None => None,
    };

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

    let (runner, local_runner, runner_name): (
        Arc<dyn JobRunner>,
        Option<Arc<LocalWorktreeRunner>>,
        &'static str,
    ) = match args.runner {
        RunnerMode::Local => {
            std::fs::create_dir_all(&args.data_dir)?;
            let worktrees_dir = args.data_dir.join("worktrees");
            let lr = Arc::new(LocalWorktreeRunner::new(worktrees_dir)?);
            (
                Arc::clone(&lr) as Arc<dyn JobRunner>,
                Some(lr),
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
            (
                Arc::new(K8sPodRunner::try_default(cfg).await?),
                None,
                "k8s-pod",
            )
        }
    };

    let default_repo = match args.default_repo {
        Some(p) => p,
        None => std::env::current_dir()?,
    };

    let k8s_pvc_mount_path = args
        .k8s_pvc_mount_path
        .filter(|p| !p.as_os_str().is_empty());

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

    let encryption_key = args
        .encryption_key
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let audit_webhook_url = args
        .audit_webhook_url
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let audit_webhook_secret = args
        .audit_webhook_secret
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let runtime_secrets: Vec<String> = [
        token.clone(),
        encryption_key.clone(),
        webhook_url.clone(),
        webhook_secret.clone(),
        database_url_clean.clone(),
        slack_webhook_url.clone(),
        audit_webhook_url.clone(),
        audit_webhook_secret.clone(),
    ]
    .into_iter()
    .flatten()
    .collect();
    let redactor = Arc::new(SecretRedactor::new(runtime_secrets));

    let secret_box = SecretBox::from_env_or_data_dir(encryption_key.as_deref(), &args.data_dir)?;
    let settings = Arc::new(
        SettingsService::new(store.clone(), secret_box, Arc::clone(&redactor)).await?,
    );
    let repos_dir = args.data_dir.join("repos");

    let notifier = Notifier::new(
        NotificationConfig {
            webhook_url,
            webhook_secret,
            slack_webhook_url,
            public_url: public_url.clone(),
        },
        Arc::clone(&redactor),
    );

    let audit = Arc::new(AuditService::new(
        store.clone(),
        Arc::clone(&redactor),
        AuditWebhookConfig {
            url: audit_webhook_url,
            secret: audit_webhook_secret,
        },
    ));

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

    let metrics = Metrics::new();
    let rate_limiter = Arc::new(IpRateLimiter::new(
        args.rate_limit_rps,
        args.rate_limit_burst,
        args.trusted_proxy_ips.clone(),
    ));
    let shutting_down = Arc::new(AtomicBool::new(false));
    let shutdown_token = CancellationToken::new();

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
            local_runner,
            k8s_pvc_mount_path: k8s_pvc_mount_path.clone(),
            default_repo_path: default_repo.clone(),
            repos_dir: repos_dir.clone(),
            allowed_repo_roots,
            settings: Arc::clone(&settings),
            max_concurrent_jobs: args.max_concurrent_jobs,
            default_max_turns: args.default_max_turns,
            default_max_cost_usd: args.default_max_cost_usd,
            audit: Arc::clone(&audit),
            max_job_age,
            max_audit_age,
            max_jobs: args.max_jobs,
            metrics: Arc::clone(&metrics),
        },
    );

    manager.reconcile_on_startup().await?;
    manager.start_cluster_sync();

    // Background periodic retention & orphaned worktree GC task
    let gc_interval = Duration::from_secs(args.gc_interval_secs.max(10));
    {
        let gc_manager = Arc::clone(&manager);
        let gc_shutdown = shutdown_token.clone();
        tokio::spawn(async move {
            tokio::select! {
                _ = gc_shutdown.cancelled() => return,
                _ = tokio::time::sleep(Duration::from_secs(15)) => {}
            }
            let _ = gc_manager.run_retention_and_gc().await;

            let mut ticker = tokio::time::interval(gc_interval);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            ticker.tick().await;
            loop {
                tokio::select! {
                    _ = gc_shutdown.cancelled() => break,
                    _ = ticker.tick() => {
                        let _ = gc_manager.run_retention_and_gc().await;
                    }
                }
            }
        });
    }

    let state = AppState {
        manager: Arc::clone(&manager),
        settings: Arc::clone(&settings),
        pty: Arc::clone(&pty),
        metrics,
        rate_limiter,
        shutting_down: Arc::clone(&shutting_down),
        shutdown_token: shutdown_token.clone(),
        metrics_public: args.metrics_public,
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
        .merge(api::metrics_router(state.clone()))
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
    if let Some(ref pvc_path) = k8s_pvc_mount_path {
        info!(
            "Kubernetes shared RWX PVC mounted at: {}",
            pvc_path.display()
        );
    }
    if args.rate_limit_rps > 0.0 {
        info!(
            rps = args.rate_limit_rps,
            burst = args.rate_limit_burst,
            "Per-IP API rate limiting enabled"
        );
    }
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

    let (sig_tx, sig_rx) = tokio::sync::oneshot::channel::<()>();
    let shutting_down_flag = Arc::clone(&shutting_down);
    let ws_shutdown_token = shutdown_token.clone();
    tokio::spawn(async move {
        shutdown_signal().await;
        shutting_down_flag.store(true, Ordering::SeqCst);
        ws_shutdown_token.cancel();
        let _ = sig_tx.send(());
    });

    let grace = Duration::from_secs(args.shutdown_grace_secs.max(1));
    let mut serve_handle = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(async move {
            let _ = sig_rx.await;
        })
        .await
    });

    tokio::select! {
        res = &mut serve_handle => {
            if let Ok(Err(e)) = res {
                return Err(e.into());
            }
        }
        _ = shutdown_token.cancelled() => {
            info!(grace_secs = grace.as_secs(), "draining in-flight HTTP/WS connections…");
            match tokio::time::timeout(grace, &mut serve_handle).await {
                Ok(Ok(Ok(()))) => {}
                Ok(Ok(Err(e))) => return Err(e.into()),
                Ok(Err(e)) => warn!(error = %e, "HTTP server task join error"),
                Err(_) => {
                    warn!(grace_secs = grace.as_secs(), "graceful HTTP drain timed out; forcing shutdown");
                    serve_handle.abort();
                }
            }
        }
    }

    info!("Draining PTY sessions and active local jobs…");
    let _ = tokio::time::timeout(grace, async {
        pty.close_all().await;
        manager.shutdown().await;
    })
    .await;
    info!("Burl server shutdown complete");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_duration_specs_accurately() {
        assert_eq!(
            parse_duration_spec("30d").unwrap(),
            Duration::from_secs(30 * 86_400)
        );
        assert_eq!(
            parse_duration_spec("24h").unwrap(),
            Duration::from_secs(24 * 3_600)
        );
        assert_eq!(
            parse_duration_spec("15m").unwrap(),
            Duration::from_secs(15 * 60)
        );
        assert_eq!(parse_duration_spec("90s").unwrap(), Duration::from_secs(90));
        assert_eq!(parse_duration_spec("120").unwrap(), Duration::from_secs(120));

        assert!(parse_duration_spec("").is_err());
        assert!(parse_duration_spec("0d").is_err());
        assert!(parse_duration_spec("-5h").is_err());
        assert!(parse_duration_spec("10w").is_err());
    }
}
