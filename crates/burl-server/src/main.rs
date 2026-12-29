mod api;
mod artifacts;
mod assets;
mod audit;
mod auth;
mod cli;
mod forge;
mod ldap;
mod lsp;
mod manager;
mod metrics;
mod node_agent;
mod nodes;
mod notify;
mod oidc;
mod pipelines;
mod preview;
mod projects;
mod provider_auth;
mod pty;
mod ratelimit;
mod redact;
mod repos;
mod scheduler;
mod settings;
mod slurm_cluster;
mod suggested_actions;
mod tls;
mod webpush;
mod worker;
mod workspace;

use crate::api::AppState;
use crate::forge::ForgeService;
use crate::artifacts::{ArtifactStore, S3ArtifactConfig};
use crate::pipelines::PipelineManager;
use crate::audit::{AuditService, AuditWebhookConfig};
use crate::auth::{hash_password_async, PresenceTracker};
use crate::ldap::LdapConfig;
use crate::manager::{JobManager, JobManagerConfig};
use crate::metrics::Metrics;
use crate::nodes::{HybridFleetRunner, NodeFleet};
use crate::notify::{NotificationConfig, Notifier};
use crate::oidc::{OidcConfig, OidcService};
use crate::preview::{build_preview_http_client, PreviewPolicy, PreviewTicketStore};
use crate::provider_auth::ProviderAuthService;
use crate::pty::PtyManager;
use crate::ratelimit::IpRateLimiter;
use crate::redact::SecretRedactor;
use crate::settings::{SecretBox, SettingsService};
use crate::webpush::WebPushService;
use anyhow::{bail, Result};
use axum::extract::Request;
use axum::http::{header, HeaderValue, Method};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::Router;
use burl_core::{DataLayout, JobRunner, JobVisibility, ProjectSourceKind, Role};
use burl_runner_container::{ContainerEngine, ContainerRunner, ContainerRunnerConfig};
use burl_runner_k8s::{K8sPodRunner, K8sRunnerConfig};
use burl_runner_local::{
    LocalSandboxConfig, LocalSandboxLimits, LocalSandboxMode, LocalWorktreeRunner,
};
use burl_runner_slurm::{SlurmJobRunner, SlurmRunnerConfig};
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
    Serve(Box<ServeArgs>),
    /// Launch a new agentic coding job on a Burl server
    Run(Box<cli::RunArgs>),
    /// List jobs on a Burl server
    #[command(alias = "list")]
    Ls(cli::LsArgs),
    /// Fetch or live-stream (`-f`) logs & structured events for a job
    Logs(cli::LogsArgs),
    /// Cancel a queued or running job
    Cancel(cli::CancelArgs),
    /// Attach an interactive terminal to a job's PTY, Docker/Podman container, or Kubernetes Pod shell
    Attach(cli::AttachArgs),
    /// Spawn an ephemeral toolchain build/test container mounted on the current job's /workspace
    #[command(alias = "sandbox")]
    ContainerRun(cli::ContainerRunArgs),
    /// Spawn a follow-up or parallel child job from inside an active Burl job (requires Auto-Create Jobs)
    SpawnJob(cli::SpawnJobArgs),
    /// Submit, monitor, inspect logs, or cancel test/compute jobs on a configured SLURM HPC cluster
    Slurm(cli::SlurmArgs),
    /// Run a headless Native Rust Agent worker connected to a Burl control plane (used inside K8s Pods and Docker/Podman containers)
    Worker(worker::WorkerArgs),
    /// Run a remote Burl compute node daemon that connects outbound to a Burl control plane and executes jobs
    Node(Box<node_agent::NodeArgs>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum RunnerMode {
    Local,
    Container,
    Docker,
    Podman,
    Nodes,
    K8s,
    Slurm,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum LocalSandboxArg {
    /// Automatically enable Bubblewrap (`bwrap`) user+mount+PID namespace isolation when available on Linux
    Auto,
    /// Require Bubblewrap (`bwrap`) namespace isolation (fail fast if unavailable)
    Bwrap,
    /// Disable local namespace sandboxing
    None,
}

impl From<LocalSandboxArg> for LocalSandboxMode {
    fn from(value: LocalSandboxArg) -> Self {
        match value {
            LocalSandboxArg::Auto => LocalSandboxMode::Auto,
            LocalSandboxArg::Bwrap => LocalSandboxMode::Bwrap,
            LocalSandboxArg::None => LocalSandboxMode::None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum DefaultVisibilityArg {
    /// Automatically default to `private` when multi-user auth is enabled, and `shared` in single-user loopback mode
    Auto,
    /// Always default newly created jobs, projects, and comparisons to `private`
    Private,
    /// Always default newly created jobs, projects, and comparisons to `shared`
    Shared,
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

    /// Execution runner backend: `local` (git worktrees), `container` (OCI containers via auto-detected Docker/Podman; `docker`/`podman` aliases also accepted), `nodes` (remote compute node fleet), `k8s` (Kubernetes Pods), or `slurm` (HPC SLURM cluster)
    #[arg(long, env = "BURL_RUNNER", value_enum, default_value_t = RunnerMode::Local)]
    runner: RunnerMode,

    /// Per-job Linux user+mount+PID namespace sandbox for `--runner local`: `auto` (use `bwrap` when supported; promoted to required `bwrap` in multi-user mode), `bwrap` (require `bwrap`), or `none`
    #[arg(long, env = "BURL_LOCAL_SANDBOX", value_enum, default_value_t = LocalSandboxArg::Auto)]
    local_sandbox: LocalSandboxArg,

    /// Use a fresh ephemeral per-job HOME directory inside sandboxes/containers instead of mounting the user's persistent virtual home drive
    #[arg(long, env = "BURL_EPHEMERAL_JOB_HOME", default_value_t = false)]
    ephemeral_job_home: bool,

    /// Explicitly allow unsandboxed `--runner local` execution when multi-user authentication is enabled (NOT recommended for untrusted users)
    #[arg(long, env = "BURL_ALLOW_UNSANDBOXED_MULTIUSER", default_value_t = false)]
    allow_unsandboxed_multiuser: bool,

    /// Disable unsandboxed host LSP language servers (sandboxed `bwrap` LSP still works when enabled)
    #[arg(long, env = "BURL_DISABLE_HOST_LSP", default_value_t = false)]
    disable_host_lsp: bool,

    /// Default visibility for new jobs, projects, and comparisons when omitted: `auto` (`private` in multi-user mode, `shared` in single-user mode), `private`, or `shared`
    #[arg(long, env = "BURL_DEFAULT_VISIBILITY", value_enum, default_value_t = DefaultVisibilityArg::Auto)]
    default_visibility: DefaultVisibilityArg,

    /// Optional comma-separated extra host directories mounted read-only inside local `bwrap` sandboxes (e.g. `/opt/cuda,/srv/datasets`)
    #[arg(long, env = "BURL_LOCAL_SANDBOX_RO_BINDS", value_delimiter = ',')]
    local_sandbox_ro_bind: Vec<PathBuf>,

    /// Expose host GPU devices (`/dev/dri`, `/dev/kfd`, `/dev/nvidia*`) inside local `bwrap` sandboxes
    #[arg(long, env = "BURL_LOCAL_SANDBOX_GPU", default_value_t = false)]
    local_sandbox_gpu: bool,

    /// Optional cgroup v2 memory limit for local `bwrap` sandboxes via `systemd-run --user --scope` (e.g. `4G`, `2048M`)
    #[arg(long, env = "BURL_LOCAL_SANDBOX_MEMORY")]
    local_sandbox_memory: Option<String>,

    /// Optional cgroup v2 CPU limit (in cores) for local `bwrap` sandboxes via `systemd-run --user --scope` (e.g. `2` -> `CPUQuota=200%`)
    #[arg(long, env = "BURL_LOCAL_SANDBOX_CPUS")]
    local_sandbox_cpus: Option<f64>,

    /// Optional cgroup v2 PID/task limit for local `bwrap` sandboxes via `systemd-run --user --scope` (e.g. `512`)
    #[arg(long, env = "BURL_LOCAL_SANDBOX_PIDS")]
    local_sandbox_pids: Option<u32>,

    /// Optional per-user disk storage quota in MiB across home drive, private projects, repos, and worktrees (0 or unset = unlimited)
    #[arg(long, env = "BURL_MAX_USER_STORAGE_MB")]
    max_user_storage_mb: Option<u64>,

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
    /// Maximum number of concurrently executing jobs globally (excess jobs wait in fair-use queue; 0 = unlimited)
    #[arg(long, env = "BURL_MAX_CONCURRENT_JOBS", default_value_t = 4)]
    max_concurrent_jobs: usize,

    /// Optional default maximum concurrently executing jobs per user (excess jobs wait in fair-use queue; 0 = unlimited)
    #[arg(long, env = "BURL_MAX_CONCURRENT_JOBS_PER_USER")]
    max_concurrent_jobs_per_user: Option<usize>,

    /// Optional default maximum queued (waiting) jobs per user (0 or unset = unlimited)
    #[arg(long, env = "BURL_MAX_QUEUED_JOBS_PER_USER")]
    max_queued_jobs_per_user: Option<usize>,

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

    // --- Live App Preview Proxy options (Phase 15) ---
    /// Disable the authenticated per-job live app preview reverse proxy
    #[arg(long, env = "BURL_DISABLE_PREVIEW", default_value_t = false)]
    disable_preview: bool,

    /// Optional comma-separated allowlist of TCP ports or ranges for live app preview
    /// (e.g. `3000-3999,5173,8000-8999`). Defaults to non-privileged dev ports (1024-65535)
    /// minus Burl's own port and sensitive database/infrastructure ports.
    #[arg(long, env = "BURL_PREVIEW_ALLOW_PORTS")]
    preview_allow_ports: Option<String>,

    /// Dedicated wildcard base domain for isolated live-preview origins
    /// (e.g. `preview.burl.local` -> `<job_id>-<port>.preview.burl.local`).
    /// When set, preview apps run on an isolated origin authenticated by short-lived single-job tickets.
    #[arg(long, env = "BURL_PREVIEW_DOMAIN")]
    preview_domain: Option<String>,

    /// Dedicated HTTP port for isolated live-preview origins (e.g. `3081`).
    /// Used when `--preview-domain` is not configured; isolates preview cookies/DOM from the control plane.
    #[arg(long, env = "BURL_PREVIEW_PORT")]
    preview_port: Option<u16>,

    // --- OCI Container Runner options (Docker / Podman, Phase 16) ---
    /// Default OCI container image for `--runner container` (`docker`/`podman`) jobs
    #[arg(
        long,
        env = "BURL_CONTAINER_IMAGE",
        default_value = "ghcr.io/burl-dev/burl-agent:latest"
    )]
    container_image: String,

    /// Optional explicit container CLI binary override (e.g. `nerdctl`, `/opt/podman/bin/podman`)
    #[arg(long, env = "BURL_CONTAINER_CLI")]
    container_cli: Option<String>,

    /// Optional container network mode (e.g. `none`, `bridge`, `slirp4netns`, or custom network)
    #[arg(long, env = "BURL_CONTAINER_NETWORK")]
    container_network: Option<String>,

    /// Optional container memory limit passed to `--memory` (e.g. `4g`)
    #[arg(long, env = "BURL_CONTAINER_MEMORY")]
    container_memory: Option<String>,

    /// Optional container CPU limit passed to `--cpus` (e.g. `2`)
    #[arg(long, env = "BURL_CONTAINER_CPUS")]
    container_cpus: Option<String>,

    /// Maximum PIDs inside each agent container (`--pids-limit`)
    #[arg(long, env = "BURL_CONTAINER_PIDS_LIMIT", default_value_t = 512)]
    container_pids_limit: u32,

    /// Optional SELinux bind-mount relabel suffix (`Z` for private or `z` for shared)
    #[arg(long, env = "BURL_CONTAINER_SELINUX_RELABEL")]
    container_selinux_relabel: Option<String>,

    /// Disable automatic `--userns=keep-id` when using Podman as the container engine
    #[arg(long, env = "BURL_PODMAN_NO_USERNS_KEEP_ID", default_value_t = false)]
    podman_no_userns_keep_id: bool,

    /// Opt-in to adding `--add-host=host.docker.internal:host-gateway` to agent containers.
    /// Disabled by default to prevent containerized agents from reaching host loopback services.
    #[arg(long, env = "BURL_CONTAINER_ADD_HOST_GATEWAY", default_value_t = false)]
    container_add_host_gateway: bool,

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

    /// Optional dedicated PVC name for shared provider CLI auth tokens (defaults to --k8s-pvc-name)
    #[arg(long, env = "BURL_K8S_AUTH_PVC_NAME")]
    k8s_auth_pvc_name: Option<String>,

    /// Optional mount path inside the burl-server Pod where the shared RWX workspaces PVC is mounted
    /// (enables file browsing, editing, and git diffs for completed K8s jobs after Pods exit)
    #[arg(long, env = "BURL_K8S_PVC_MOUNT_PATH")]
    k8s_pvc_mount_path: Option<PathBuf>,

    /// Optional explicit root directory for persistent per-user virtual home drives (`users/<uuid>` and `shared`)
    /// (defaults to `<k8s-pvc-mount-path>/homes` when a shared PVC is mounted, or `<data-dir>/homes`)
    #[arg(long, env = "BURL_HOME_DRIVES_DIR")]
    home_drives_dir: Option<PathBuf>,

    /// Optional explicit directory for shared provider account CLI credentials/tokens
    /// (deprecated alias for `--home-drives-dir`; defaults to `--home-drives-dir`)
    #[arg(long, env = "BURL_AUTH_STORE_DIR")]
    auth_store_dir: Option<PathBuf>,

    /// Optional explicit root directory for cloned/shared and per-user repositories (`shared/<slug>` and `users/<uuid>/<slug>`)
    /// (defaults to `<k8s-pvc-mount-path>/repos` when a shared PVC is mounted, or `<data-dir>/repos`)
    #[arg(long, env = "BURL_REPOS_DIR")]
    repos_dir: Option<PathBuf>,

    /// Optional explicit root directory for managed Projects (`shared/<slug>` and `users/<uuid>/<slug>`)
    /// (defaults to `<k8s-pvc-mount-path>/projects` when a shared PVC is mounted, or `<data-dir>/projects`)
    #[arg(long, env = "BURL_PROJECTS_DIR")]
    projects_dir: Option<PathBuf>,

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

    // --- SLURM HPC Runner options (`--runner slurm`) ---
    /// Optional SLURM partition (`--partition`)
    #[arg(long, env = "BURL_SLURM_PARTITION")]
    slurm_partition: Option<String>,

    /// Optional SLURM account (`--account`)
    #[arg(long, env = "BURL_SLURM_ACCOUNT")]
    slurm_account: Option<String>,

    /// Optional SLURM QoS (`--qos`)
    #[arg(long, env = "BURL_SLURM_QOS")]
    slurm_qos: Option<String>,

    /// Optional SLURM wall-clock time limit (`--time`, e.g. `02:00:00`)
    #[arg(long, env = "BURL_SLURM_TIME_LIMIT")]
    slurm_time_limit: Option<String>,

    /// Optional SLURM memory request (`--mem`, e.g. `8G`, `16384M`)
    #[arg(long, env = "BURL_SLURM_MEM")]
    slurm_mem: Option<String>,

    /// Optional SLURM CPUs per task (`--cpus-per-task`)
    #[arg(long, env = "BURL_SLURM_CPUS")]
    slurm_cpus: Option<u32>,

    /// Optional SLURM GPU specification (`--gpus`, e.g. `1` or `a100:1`)
    #[arg(long, env = "BURL_SLURM_GPUS")]
    slurm_gpus: Option<String>,

    /// Optional SLURM generic resource request (`--gres`, e.g. `gpu:1`)
    #[arg(long, env = "BURL_SLURM_GRES")]
    slurm_gres: Option<String>,

    /// Optional Apptainer/Singularity container image (`.sif` or `docker://...`) for SLURM jobs
    #[arg(long, env = "BURL_SLURM_CONTAINER_IMAGE")]
    slurm_container_image: Option<String>,

    /// HPC container CLI for `--slurm-container-image` (`apptainer`, `singularity`, or `none`)
    #[arg(long, env = "BURL_SLURM_CONTAINER_RUNTIME")]
    slurm_container_runtime: Option<String>,

    /// Extra `sbatch` arguments (repeatable or comma-separated, e.g. `--slurm-sbatch-arg=--constraint=nvme`)
    #[arg(long, env = "BURL_SLURM_SBATCH_ARGS", value_delimiter = ',')]
    slurm_sbatch_arg: Vec<String>,

    /// Optional shared filesystem directory for SLURM worktrees & `.burl-slurm/` state (defaults to `<data-dir>/worktrees`)
    #[arg(long, env = "BURL_SLURM_SHARED_DIR")]
    slurm_shared_dir: Option<PathBuf>,

    /// Override `sbatch` binary path
    #[arg(long, env = "BURL_SLURM_SBATCH_BIN", default_value = "sbatch")]
    slurm_sbatch_bin: String,

    /// Override `squeue` binary path
    #[arg(long, env = "BURL_SLURM_SQUEUE_BIN", default_value = "squeue")]
    slurm_squeue_bin: String,

    /// Override `sacct` binary path
    #[arg(long, env = "BURL_SLURM_SACCT_BIN", default_value = "sacct")]
    slurm_sacct_bin: String,

    /// Override `scancel` binary path
    #[arg(long, env = "BURL_SLURM_SCANCEL_BIN", default_value = "scancel")]
    slurm_scancel_bin: String,

    /// Internal control-plane URL reachable by containerized `burl worker` Pods and remote compute nodes
    /// (defaults to `BURL_PUBLIC_URL` when set, or `http://127.0.0.1:<port>` locally; same-host local
    /// sandboxed workers always dial the local bind address directly)
    #[arg(long, env = "BURL_CONTROL_PLANE_URL")]
    control_plane_url: Option<String>,

    /// Optional PEM CA certificate file forwarded to spawned `burl worker` processes connecting over HTTPS
    #[arg(long, env = "BURL_CA_CERT")]
    ca_cert: Option<PathBuf>,

    /// Forward `BURL_TLS_INSECURE=true` to spawned `burl worker` processes (for self-signed HTTPS proxies)
    #[arg(long, env = "BURL_TLS_INSECURE", default_value_t = false)]
    tls_insecure: bool,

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

    // --- Phase 9: Multi-User Identity, Sessions & Enterprise OIDC SSO ---
    /// OIDC Issuer URL (e.g. https://accounts.google.com, https://corp.okta.com/oauth2/default)
    #[arg(long, env = "BURL_OIDC_ISSUER_URL")]
    oidc_issuer_url: Option<String>,

    /// OIDC Client ID
    #[arg(long, env = "BURL_OIDC_CLIENT_ID")]
    oidc_client_id: Option<String>,

    /// Optional OIDC Client Secret (confidential clients; public PKCE clients may omit)
    #[arg(long, env = "BURL_OIDC_CLIENT_SECRET")]
    oidc_client_secret: Option<String>,

    /// Optional explicit OIDC Redirect URI (defaults to `<public-url or request origin>/api/v1/auth/oidc/callback`)
    #[arg(long, env = "BURL_OIDC_REDIRECT_URL")]
    oidc_redirect_url: Option<String>,

    /// Display label for the SSO sign-in button in the Web UI (e.g. Okta, GitHub, Google)
    #[arg(long, env = "BURL_OIDC_PROVIDER_NAME", default_value = "SSO")]
    oidc_provider_name: String,

    /// Space-separated OIDC scopes requested during SSO sign-in
    #[arg(
        long,
        env = "BURL_OIDC_SCOPES",
        default_value = "openid profile email groups"
    )]
    oidc_scopes: String,

    /// JWT / userinfo claim name carrying group memberships for RBAC role mapping
    #[arg(long, env = "BURL_OIDC_GROUP_CLAIM", default_value = "groups")]
    oidc_group_claim: String,

    /// Comma-separated IdP group names mapped to the `admin` role
    #[arg(long, env = "BURL_OIDC_ADMIN_GROUPS", value_delimiter = ',')]
    oidc_admin_group: Vec<String>,

    /// Comma-separated IdP group names mapped to the `operator` role
    #[arg(long, env = "BURL_OIDC_OPERATOR_GROUPS", value_delimiter = ',')]
    oidc_operator_group: Vec<String>,

    /// Comma-separated IdP group names mapped to the `developer` role
    #[arg(long, env = "BURL_OIDC_DEVELOPER_GROUPS", value_delimiter = ',')]
    oidc_developer_group: Vec<String>,

    /// Comma-separated IdP group names mapped to the `approver` role
    #[arg(long, env = "BURL_OIDC_APPROVER_GROUPS", value_delimiter = ',')]
    oidc_approver_group: Vec<String>,

    /// Comma-separated IdP group names mapped to the `viewer` role
    #[arg(long, env = "BURL_OIDC_VIEWER_GROUPS", value_delimiter = ',')]
    oidc_viewer_group: Vec<String>,

    /// Default RBAC role for newly JIT-provisioned OIDC or trusted-proxy users when no group rule matches
    #[arg(long, env = "BURL_OIDC_DEFAULT_ROLE", default_value = "developer")]
    oidc_default_role: String,

    /// Lifetime of browser `HttpOnly` session cookies (e.g. `7d`, `24h`, `12h`)
    #[arg(long, env = "BURL_SESSION_TTL", default_value = "7d")]
    session_ttl: String,

    // --- Local Database Users & Bootstrap Admin ---
    /// Enable local database username/password authentication on the login screen
    #[arg(long, env = "BURL_LOCAL_AUTH", default_value_t = false)]
    local_auth: bool,

    /// Bootstrap initial local Admin username (paired with `--bootstrap-admin-password`)
    #[arg(long, env = "BURL_BOOTSTRAP_ADMIN_USERNAME", default_value = "admin")]
    bootstrap_admin_username: String,

    /// Bootstrap initial local Admin password (idempotent: sets password only if user does not exist or has no password yet; auto-redacted)
    #[arg(long, env = "BURL_BOOTSTRAP_ADMIN_PASSWORD")]
    bootstrap_admin_password: Option<String>,

    /// Optional email for the bootstrapped local Admin account
    #[arg(long, env = "BURL_BOOTSTRAP_ADMIN_EMAIL")]
    bootstrap_admin_email: Option<String>,

    // --- LDAP Directory Authentication ---
    /// LDAP server URL (e.g. `ldaps://ldap.example.com:636` or `ldap://ldap.example.com:389`)
    #[arg(long, env = "BURL_LDAP_URL")]
    ldap_url: Option<String>,

    /// Upgrade a plain `ldap://` connection via StartTLS
    #[arg(long, env = "BURL_LDAP_START_TLS", default_value_t = false)]
    ldap_start_tls: bool,

    /// Skip TLS certificate verification for LDAPS/StartTLS (lab/self-signed only)
    #[arg(long, env = "BURL_LDAP_INSECURE_SKIP_VERIFY", default_value_t = false)]
    ldap_insecure_skip_verify: bool,

    /// Optional PEM CA certificate (file path or inline PEM) trusted for LDAPS/StartTLS
    #[arg(long, env = "BURL_LDAP_CA_CERT")]
    ldap_ca_cert: Option<String>,

    /// Optional service account bind DN for LDAP user searches
    #[arg(long, env = "BURL_LDAP_BIND_DN")]
    ldap_bind_dn: Option<String>,

    /// Optional service account bind password (auto-redacted & stripped from child processes)
    #[arg(long, env = "BURL_LDAP_BIND_PASSWORD")]
    ldap_bind_password: Option<String>,

    /// Base DN for LDAP user searches (e.g. `ou=people,dc=example,dc=com`)
    #[arg(long, env = "BURL_LDAP_USER_BASE_DN", default_value = "")]
    ldap_user_base_dn: String,

    /// RFC 4515 LDAP user search filter (`{username}` is escaped before substitution)
    #[arg(
        long,
        env = "BURL_LDAP_USER_FILTER",
        default_value = "(&(objectClass=person)(|(uid={username})(sAMAccountName={username})(mail={username})))"
    )]
    ldap_user_filter: String,

    /// Optional direct-bind DN template (e.g. `uid={username},ou=people,dc=example,dc=com` or `{username}@corp.local`)
    #[arg(long, env = "BURL_LDAP_USER_DN_TEMPLATE")]
    ldap_user_dn_template: Option<String>,

    /// LDAP attribute for username
    #[arg(long, env = "BURL_LDAP_USERNAME_ATTR", default_value = "uid")]
    ldap_username_attr: String,

    /// LDAP attribute for display name
    #[arg(long, env = "BURL_LDAP_DISPLAY_NAME_ATTR", default_value = "cn")]
    ldap_display_name_attr: String,

    /// LDAP attribute for email
    #[arg(long, env = "BURL_LDAP_EMAIL_ATTR", default_value = "mail")]
    ldap_email_attr: String,

    /// LDAP user attribute containing group DNs/names
    #[arg(long, env = "BURL_LDAP_GROUP_ATTR", default_value = "memberOf")]
    ldap_group_attr: String,

    /// Optional separate group search base DN (for directories without `memberOf`)
    #[arg(long, env = "BURL_LDAP_GROUP_BASE_DN")]
    ldap_group_base_dn: Option<String>,

    /// Group search filter (`{dn}` and `{username}` are safely escaped)
    #[arg(
        long,
        env = "BURL_LDAP_GROUP_FILTER",
        default_value = "(|(member={dn})(uniqueMember={dn})(memberUid={username}))"
    )]
    ldap_group_filter: String,

    /// Comma-separated LDAP group DNs or CNs mapped to the `admin` role
    #[arg(long, env = "BURL_LDAP_ADMIN_GROUPS", value_delimiter = ',')]
    ldap_admin_group: Vec<String>,

    /// Comma-separated LDAP group DNs or CNs mapped to the `operator` role
    #[arg(long, env = "BURL_LDAP_OPERATOR_GROUPS", value_delimiter = ',')]
    ldap_operator_group: Vec<String>,

    /// Comma-separated LDAP group DNs or CNs mapped to the `developer` role
    #[arg(long, env = "BURL_LDAP_DEVELOPER_GROUPS", value_delimiter = ',')]
    ldap_developer_group: Vec<String>,

    /// Comma-separated LDAP group DNs or CNs mapped to the `approver` role
    #[arg(long, env = "BURL_LDAP_APPROVER_GROUPS", value_delimiter = ',')]
    ldap_approver_group: Vec<String>,

    /// Comma-separated LDAP group DNs or CNs mapped to the `viewer` role
    #[arg(long, env = "BURL_LDAP_VIEWER_GROUPS", value_delimiter = ',')]
    ldap_viewer_group: Vec<String>,

    /// Default RBAC role for LDAP users when no group rule matches
    #[arg(long, env = "BURL_LDAP_DEFAULT_ROLE", default_value = "developer")]
    ldap_default_role: String,

    // --- Phase 10: Pipeline Artifacts Storage (Local / RWX PVC / S3-compatible) ---
    /// Optional explicit directory for pipeline artifacts (defaults to `<k8s-pvc-mount-path>/artifacts` or `<data-dir>/artifacts`)
    #[arg(long, env = "BURL_ARTIFACTS_DIR")]
    artifacts_dir: Option<PathBuf>,

    /// Optional S3-compatible bucket name for durable pipeline artifact storage
    #[arg(long, env = "BURL_S3_BUCKET")]
    s3_bucket: Option<String>,

    /// Optional S3-compatible endpoint URL (e.g. MinIO, Cloudflare R2, LocalStack)
    #[arg(long, env = "BURL_S3_ENDPOINT")]
    s3_endpoint: Option<String>,

    /// AWS / S3 region for artifact storage
    #[arg(long, env = "BURL_S3_REGION", default_value = "us-east-1")]
    s3_region: String,

    /// Optional S3 key prefix for pipeline artifacts
    #[arg(long, env = "BURL_S3_PREFIX", default_value = "burl-artifacts")]
    s3_prefix: String,

    /// S3 access key ID
    #[arg(long, env = "BURL_S3_ACCESS_KEY")]
    s3_access_key: Option<String>,

    /// S3 secret access key (auto-redacted)
    #[arg(long, env = "BURL_S3_SECRET_KEY")]
    s3_secret_key: Option<String>,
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

async fn security_headers_middleware(
    axum::extract::State(csp_header): axum::extract::State<HeaderValue>,
    req: Request,
    next: Next,
) -> Response {
    let is_preview = {
        let p = req.uri().path();
        p.starts_with("/api/v1/jobs/") && p.contains("/preview/")
    };
    let mut res = next.run(req).await;
    let headers = res.headers_mut();
    if is_preview {
        headers.insert(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        );
        headers.insert(
            header::X_FRAME_OPTIONS,
            HeaderValue::from_static("SAMEORIGIN"),
        );
        headers.insert(
            header::REFERRER_POLICY,
            HeaderValue::from_static("same-origin"),
        );
        headers.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("frame-ancestors 'self'"),
        );
        return res;
    }
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(header::CONTENT_SECURITY_POLICY, csp_header);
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
    burl_core::init_tls_provider();
    let cli = Cli::parse();
    match cli.command {
        Some(Commands::Run(a)) => cli::cmd_run(*a).await,
        Some(Commands::Ls(a)) => cli::cmd_ls(a).await,
        Some(Commands::Logs(a)) => cli::cmd_logs(a).await,
        Some(Commands::Cancel(a)) => cli::cmd_cancel(a).await,
        Some(Commands::Attach(a)) => cli::cmd_attach(a).await,
        Some(Commands::ContainerRun(a)) => cli::cmd_container_run(a).await,
        Some(Commands::SpawnJob(a)) => cli::cmd_spawn_job(a).await,
        Some(Commands::Slurm(a)) => cli::cmd_slurm(a).await,
        Some(Commands::Worker(a)) => {
            tracing_subscriber::fmt()
                .with_env_filter(
                    EnvFilter::try_from_default_env()
                        .unwrap_or_else(|_| EnvFilter::new("burl_server=info,burl_agent=info")),
                )
                .init();
            worker::cmd_worker(a).await
        }
        Some(Commands::Node(a)) => {
            tracing_subscriber::fmt()
                .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| {
                    EnvFilter::new(
                        "burl_server=info,burl_runner_local=info,burl_runner_container=info",
                    )
                }))
                .init();
            node_agent::cmd_node(*a).await
        }
        other => {
            tracing_subscriber::fmt()
                .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| {
                    EnvFilter::new(
                        "burl_server=info,burl_runner_local=info,burl_runner_k8s=info,tower_http=info",
                    )
                }))
                .init();
            let args = match other {
                Some(Commands::Serve(a)) => *a,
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

    let default_user_role: Role = args
        .oidc_default_role
        .parse()
        .map_err(|e: String| anyhow::anyhow!("invalid --oidc-default-role: {e}"))?;
    let session_ttl_secs = parse_duration_spec(&args.session_ttl)?.as_secs().max(60) as i64;

    let oidc_issuer_url = args
        .oidc_issuer_url
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let oidc_client_id = args
        .oidc_client_id
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let oidc_client_secret = args
        .oidc_client_secret
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let oidc_redirect_url = args
        .oidc_redirect_url
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let oidc_service = match (oidc_issuer_url, oidc_client_id) {
        (Some(issuer_url), Some(client_id)) => Some(Arc::new(OidcService::new(OidcConfig {
            issuer_url,
            client_id,
            client_secret: oidc_client_secret.clone(),
            redirect_url: oidc_redirect_url,
            provider_name: if args.oidc_provider_name.trim().is_empty() {
                "SSO".to_string()
            } else {
                args.oidc_provider_name.trim().to_string()
            },
            scopes: args.oidc_scopes.trim().to_string(),
            group_claim: args.oidc_group_claim.trim().to_string(),
            admin_groups: args.oidc_admin_group.clone(),
            operator_groups: args.oidc_operator_group.clone(),
            developer_groups: args.oidc_developer_group.clone(),
            approver_groups: args.oidc_approver_group.clone(),
            viewer_groups: args.oidc_viewer_group.clone(),
            default_role: default_user_role,
        }))),
        (Some(_), None) => bail!("--oidc-issuer-url requires --oidc-client-id (BURL_OIDC_CLIENT_ID)"),
        (None, Some(_)) => bail!("--oidc-client-id requires --oidc-issuer-url (BURL_OIDC_ISSUER_URL)"),
        (None, None) => None,
    };

    let ldap_default_role: Role = args
        .ldap_default_role
        .parse()
        .map_err(|e: String| anyhow::anyhow!("invalid --ldap-default-role: {e}"))?;

    let ldap_bind_password = args
        .ldap_bind_password
        .clone()
        .filter(|s| !s.is_empty());
    let bootstrap_admin_password = args
        .bootstrap_admin_password
        .clone()
        .filter(|s| !s.is_empty());

    let env_ldap_config = args
        .ldap_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|url| -> Result<LdapConfig> {
            let ca_cert_pem = match args
                .ldap_ca_cert
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(raw) if raw.contains("-----BEGIN") => Some(raw.to_string()),
                Some(path) => Some(std::fs::read_to_string(path).map_err(|e| {
                    anyhow::anyhow!("failed to read --ldap-ca-cert '{path}': {e}")
                })?),
                None => None,
            };
            Ok(LdapConfig {
                enabled: true,
                url: url.to_string(),
                start_tls: args.ldap_start_tls,
                insecure_skip_verify: args.ldap_insecure_skip_verify,
                ca_cert_pem,
                bind_dn: args
                    .ldap_bind_dn
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string),
                bind_password: ldap_bind_password.clone(),
                user_base_dn: args.ldap_user_base_dn.trim().to_string(),
                user_filter: args.ldap_user_filter.trim().to_string(),
                user_dn_template: args
                    .ldap_user_dn_template
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string),
                username_attr: args.ldap_username_attr.trim().to_string(),
                display_name_attr: args.ldap_display_name_attr.trim().to_string(),
                email_attr: args.ldap_email_attr.trim().to_string(),
                group_attr: args.ldap_group_attr.trim().to_string(),
                group_base_dn: args
                    .ldap_group_base_dn
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string),
                group_filter: args.ldap_group_filter.trim().to_string(),
                admin_groups: args.ldap_admin_group.clone(),
                operator_groups: args.ldap_operator_group.clone(),
                developer_groups: args.ldap_developer_group.clone(),
                approver_groups: args.ldap_approver_group.clone(),
                viewer_groups: args.ldap_viewer_group.clone(),
                default_role: ldap_default_role,
            })
        })
        .transpose()?;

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

    let k8s_pvc_mount_path = args
        .k8s_pvc_mount_path
        .filter(|p| !p.as_os_str().is_empty());

    let layout = Arc::new(DataLayout::new(
        args.data_dir.clone(),
        k8s_pvc_mount_path.clone(),
        args.home_drives_dir.clone(),
        args.auth_store_dir.clone(),
        args.projects_dir.clone(),
        args.repos_dir.clone(),
        args.artifacts_dir.clone(),
    ));
    let migration = layout.migrate_legacy_layout()?;
    if migration.any_changes() {
        info!(
            moved_sqlite_db = migration.moved_sqlite_db,
            moved_master_key = migration.moved_master_key,
            moved_plugins_dir = migration.moved_plugins_dir,
            migrated_shared_home_files = migration.migrated_shared_home_files,
            migrated_user_homes = migration.migrated_user_homes,
            migrated_shared_repos = migration.migrated_shared_repos,
            "migrated legacy data directory items to structured multi-user layout"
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
            let db_path = layout.sqlite_db_path();
            JobStore::connect_sqlite(&db_path).await?
        }
    };

    // Migrate legacy flat managed project directories (`<projects_dir>/<slug>`) into
    // `users/<owner>/<slug>` (Private) or `shared/<slug>` (Shared) and update DB records.
    let migrated_projects = migrate_legacy_projects(&store, &layout).await;
    if migrated_projects > 0 {
        info!(
            count = migrated_projects,
            "migrated legacy flat project directories into user/shared project roots"
        );
    }

    let artifacts_base_dir = layout.artifacts_dir().to_path_buf();
    let home_drives_dir = layout.home_drives_dir().to_path_buf();
    let repos_dir = layout.repos_dir().to_path_buf();
    let projects_dir = layout.projects_dir().to_path_buf();
    let auth_storage_kind = if args
        .home_drives_dir
        .as_ref()
        .is_some_and(|p| !p.as_os_str().is_empty())
        || args
            .auth_store_dir
            .as_ref()
            .is_some_and(|p| !p.as_os_str().is_empty())
    {
        "custom-home-drives-dir"
    } else if k8s_pvc_mount_path.is_some() {
        "k8s-rwx-pvc"
    } else {
        "data-dir"
    };
    let k8s_auth_pvc_configured = args
        .k8s_auth_pvc_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_some()
        || args
            .k8s_pvc_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_some();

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
        oidc_client_secret.clone(),
        ldap_bind_password.clone(),
        bootstrap_admin_password.clone(),
        args.s3_secret_key
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(ToString::to_string),
    ]
    .into_iter()
    .flatten()
    .collect();
    let redactor = Arc::new(SecretRedactor::new(runtime_secrets));

    let allowed_repo_roots: Vec<PathBuf> = args
        .allowed_repo_roots
        .into_iter()
        .filter(|p| !p.as_os_str().is_empty())
        .collect();

    // Match JobManager/Project allowed roots: when `--allowed-repo-roots` is set, also permit
    // Burl's managed `repos_dir` and `projects_dir`.
    let settings_allowed_roots = if allowed_repo_roots.is_empty() {
        Vec::new()
    } else {
        let mut combined = allowed_repo_roots.clone();
        combined.push(repos_dir.clone());
        combined.push(projects_dir.clone());
        combined
    };

    let secret_box =
        SecretBox::from_env_or_key_path(encryption_key.as_deref(), &layout.master_key_path())?;
    let settings = Arc::new(
        SettingsService::new(store.clone(), secret_box, Arc::clone(&redactor))
            .await?
            .with_plugins_dir(layout.plugins_dir())
            .with_allowed_roots(settings_allowed_roots)
            .with_env_ldap(env_ldap_config),
    );

    // Bootstrap initial local Admin user when BURL_BOOTSTRAP_ADMIN_PASSWORD is supplied.
    if let Some(raw_pw) = bootstrap_admin_password.clone() {
        let admin_user = args.bootstrap_admin_username.trim().to_ascii_lowercase();
        if admin_user.is_empty() || admin_user.contains(char::is_whitespace) {
            bail!("--bootstrap-admin-username must be non-empty without whitespace");
        }
        let email = args
            .bootstrap_admin_email
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        match store.get_user_by_username(&admin_user).await? {
            Some(existing) if !existing.has_password => {
                let hash = hash_password_async(raw_pw).await?;
                let _ = store.set_user_password_hash(existing.id, Some(&hash)).await?;
                if existing.role != Role::Admin {
                    let _ = store
                        .update_user_role_and_status(existing.id, Some(Role::Admin), Some(false))
                        .await?;
                }
                info!(username = %admin_user, "set local password on bootstrapped Admin user");
            }
            Some(_) => {}
            None => {
                let hash = hash_password_async(raw_pw).await?;
                let u = burl_core::User {
                    id: uuid::Uuid::new_v4(),
                    username: admin_user.clone(),
                    display_name: admin_user.clone(),
                    email,
                    avatar_url: None,
                    role: Role::Admin,
                    auth_source: "local".to_string(),
                    oidc_subject: None,
                    oidc_issuer: None,
                    ldap_dn: None,
                    has_password: true,
                    disabled: false,
                    created_at: chrono::Utc::now(),
                    last_login_at: None,
                };
                store.create_user_with_password(&u, Some(&hash)).await?;
                info!(username = %admin_user, "created bootstrapped local Admin user");
            }
        }
    }

    let ldap_enabled_at_boot = settings.ldap_enabled().await;
    let has_password_users_at_boot = store.has_password_users().await.unwrap_or(false);
    let local_auth_enabled = args.local_auth || has_password_users_at_boot;
    let password_auth_active = Arc::new(AtomicBool::new(local_auth_enabled || ldap_enabled_at_boot));

    let has_auth = token.is_some()
        || trusted_auth_header.is_some()
        || oidc_service.is_some()
        || local_auth_enabled
        || ldap_enabled_at_boot;
    let multi_user_mode = trusted_auth_header.is_some()
        || oidc_service.is_some()
        || local_auth_enabled
        || ldap_enabled_at_boot;
    let default_visibility = match args.default_visibility {
        DefaultVisibilityArg::Private => JobVisibility::Private,
        DefaultVisibilityArg::Shared => JobVisibility::Shared,
        DefaultVisibilityArg::Auto => {
            if multi_user_mode {
                JobVisibility::Private
            } else {
                JobVisibility::Shared
            }
        }
    };
    if !args.host.is_loopback() && !has_auth && !args.allow_insecure_no_auth {
        bail!(
            "Refusing to bind to non-loopback address {} without --token (BURL_TOKEN), --trusted-auth-header, --oidc-issuer-url, --ldap-url, or local database users (--local-auth / --bootstrap-admin-password). Pass --allow-insecure-no-auth only behind a trusted auth proxy.",
            args.host
        );
    }
    if !has_auth && !args.host.is_loopback() {
        warn!(
            "Running without authentication on non-loopback address {}",
            args.host
        );
    }

    struct InitializedRunner {
        runner: Option<Arc<dyn JobRunner>>,
        local_runner: Option<Arc<LocalWorktreeRunner>>,
        container_runner: Option<Arc<ContainerRunner>>,
        runner_name: &'static str,
    }

    let InitializedRunner {
        runner: base_runner,
        local_runner,
        container_runner,
        runner_name,
    } = match args.runner {
        RunnerMode::Local => {
            let effective_sandbox_mode: LocalSandboxMode = match args.local_sandbox {
                LocalSandboxArg::Auto if multi_user_mode && !args.allow_unsandboxed_multiuser => {
                    LocalSandboxMode::Bwrap
                }
                LocalSandboxArg::None if multi_user_mode && !args.allow_unsandboxed_multiuser => {
                    bail!(
                        "Refusing to start `--runner local` with `--local-sandbox none` in multi-user mode. \
                         Install Bubblewrap (`bwrap`) for mandatory namespace isolation, switch to `--runner container` / `--runner k8s`, \
                         or pass `--allow-unsandboxed-multiuser` (BURL_ALLOW_UNSANDBOXED_MULTIUSER=true) only for trusted dev environments."
                    );
                }
                other => other.into(),
            };
            let worktrees_dir = layout.worktrees_dir().to_path_buf();
            let sandbox_cfg = LocalSandboxConfig {
                mode: effective_sandbox_mode,
                extra_ro_binds: args
                    .local_sandbox_ro_bind
                    .iter()
                    .filter(|p| !p.as_os_str().is_empty())
                    .cloned()
                    .collect(),
                allow_gpu: args.local_sandbox_gpu,
                ephemeral_home: args.ephemeral_job_home,
                limits: LocalSandboxLimits {
                    memory: args
                        .local_sandbox_memory
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string),
                    cpus: args.local_sandbox_cpus,
                    pids: args.local_sandbox_pids,
                },
            };
            let lr = Arc::new(LocalWorktreeRunner::with_sandbox(
                worktrees_dir,
                sandbox_cfg,
            ).map_err(|e| {
                if multi_user_mode && !args.allow_unsandboxed_multiuser {
                    anyhow::anyhow!(
                        "{e}. Multi-user `--runner local` requires Bubblewrap (`bwrap`) isolation; \
                         switch to `--runner container` / `--runner k8s` or pass `--allow-unsandboxed-multiuser` for dev."
                    )
                } else {
                    anyhow::anyhow!("{e}")
                }
            })?);
            if multi_user_mode && !lr.sandbox_active() {
                warn!(
                    "Multi-user mode running WITHOUT local namespace sandbox (`--allow-unsandboxed-multiuser` enabled); \
                     host filesystem isolation between users is NOT enforced!"
                );
            }
            InitializedRunner {
                runner: Some(Arc::clone(&lr) as Arc<dyn JobRunner>),
                local_runner: Some(lr),
                container_runner: None,
                runner_name: "local-worktree",
            }
        }
        RunnerMode::Container | RunnerMode::Docker | RunnerMode::Podman => {
            let cli_binary = args
                .container_cli
                .as_deref()
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(ToString::to_string);
            let engine = match args.runner {
                RunnerMode::Podman => ContainerEngine::Podman,
                RunnerMode::Docker => ContainerEngine::Docker,
                RunnerMode::Container => ContainerEngine::detect(cli_binary.as_deref()),
                _ => unreachable!(),
            };
            let worktrees_dir = layout.worktrees_dir().to_path_buf();
            let cfg = ContainerRunnerConfig {
                engine,
                cli_binary,
                image: args.container_image.clone(),
                worktree_root: worktrees_dir,
                network: args
                    .container_network
                    .as_deref()
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .map(ToString::to_string),
                memory_limit: args
                    .container_memory
                    .as_deref()
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .map(ToString::to_string),
                cpu_limit: args
                    .container_cpus
                    .as_deref()
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .map(ToString::to_string),
                pids_limit: (args.container_pids_limit > 0).then_some(args.container_pids_limit),
                selinux_relabel: args
                    .container_selinux_relabel
                    .as_deref()
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .map(ToString::to_string),
                podman_userns_keep_id: !args.podman_no_userns_keep_id,
                add_host_gateway: args.container_add_host_gateway,
                artifacts_dir: Some(artifacts_base_dir.clone()),
                auth_store_dir: Some(home_drives_dir.clone()),
                home_drives_dir: Some(home_drives_dir.clone()),
                ephemeral_home: args.ephemeral_job_home,
            };
            let cr = Arc::new(ContainerRunner::new(cfg)?);
            let cli_version = cr.verify_cli().await?;
            info!(
                engine = engine.as_str(),
                cli = cr.cli_bin(),
                version = %cli_version,
                image = %args.container_image,
                "initialized OCI container runner"
            );
            if args.host.is_loopback()
                && args
                    .control_plane_url
                    .as_deref()
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .is_none()
            {
                warn!(
                    host = %args.host,
                    gateway = engine.host_gateway_hostname(),
                    "container runner bound to loopback; on Linux, containerized 'burl worker' may require --host 0.0.0.0 (with --token or OIDC) or an explicit --control-plane-url"
                );
            }
            let lr = cr.local_worktrees();
            InitializedRunner {
                runner: Some(Arc::clone(&cr) as Arc<dyn JobRunner>),
                local_runner: Some(lr),
                container_runner: Some(cr),
                runner_name: "container",
            }
        }
        RunnerMode::Nodes => {
            info!("initializing remote compute node fleet runner (all jobs dispatch to connected `burl node` instances)");
            InitializedRunner {
                runner: None,
                local_runner: None,
                container_runner: None,
                runner_name: "nodes",
            }
        }
        RunnerMode::K8s => {
            let cfg = K8sRunnerConfig {
                namespace: args.k8s_namespace.clone(),
                image: args.k8s_image.clone(),
                service_account: args.k8s_service_account.clone(),
                secret_name: args.k8s_secret_name.clone(),
                pvc_name: args.k8s_pvc_name.clone(),
                auth_pvc_name: args.k8s_auth_pvc_name.clone(),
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
            InitializedRunner {
                runner: Some(Arc::new(K8sPodRunner::try_default(cfg).await?)),
                local_runner: None,
                container_runner: None,
                runner_name: "k8s-pod",
            }
        }
        RunnerMode::Slurm => {
            let shared_root = args
                .slurm_shared_dir
                .clone()
                .unwrap_or_else(|| layout.worktrees_dir().to_path_buf());
            let cfg = SlurmRunnerConfig {
                worktree_root: shared_root.clone(),
                partition: args.slurm_partition.clone(),
                account: args.slurm_account.clone(),
                qos: args.slurm_qos.clone(),
                time_limit: args.slurm_time_limit.clone(),
                memory: args.slurm_mem.clone(),
                cpus: args.slurm_cpus,
                gpus: args.slurm_gpus.clone(),
                gres: args.slurm_gres.clone(),
                container_image: args.slurm_container_image.clone(),
                container_runtime: args.slurm_container_runtime.clone(),
                extra_sbatch_args: args.slurm_sbatch_arg.clone(),
                sbatch_bin: args.slurm_sbatch_bin.clone(),
                squeue_bin: args.slurm_squeue_bin.clone(),
                sacct_bin: args.slurm_sacct_bin.clone(),
                scancel_bin: args.slurm_scancel_bin.clone(),
                poll_interval_secs: 2,
            };
            let sr = Arc::new(SlurmJobRunner::new(cfg)?);
            let slurm_ver = sr.verify_cli().await?;
            let lr = sr.local_worktrees();
            info!(
                slurm_version = %slurm_ver,
                shared_dir = %shared_root.display(),
                partition = ?args.slurm_partition,
                "initializing SLURM HPC runner"
            );
            InitializedRunner {
                runner: Some(Arc::clone(&sr) as Arc<dyn JobRunner>),
                local_runner: Some(lr),
                container_runner: None,
                runner_name: "slurm",
            }
        }
    };

    let provider_auth = ProviderAuthService::new(
        store.clone(),
        Arc::clone(&settings),
        Arc::clone(&redactor),
        home_drives_dir.clone(),
        auth_storage_kind,
        runner_name,
        k8s_auth_pvc_configured,
    )
    .await?;

    let webpush = WebPushService::new(store.clone(), Arc::clone(&settings), public_url.clone());

    let notifier = Notifier::new(
        NotificationConfig {
            webhook_url,
            webhook_secret,
            slack_webhook_url,
            public_url: public_url.clone(),
        },
        Arc::clone(&redactor),
    )
    .with_webpush(Arc::clone(&webpush));

    let audit = Arc::new(AuditService::new(
        store.clone(),
        Arc::clone(&redactor),
        AuditWebhookConfig {
            url: audit_webhook_url,
            secret: audit_webhook_secret,
        },
    ));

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
    let auth_rate_limiter = Arc::new(IpRateLimiter::new(
        if args.rate_limit_rps > 0.0 {
            args.rate_limit_rps.min(5.0)
        } else {
            5.0
        },
        if args.rate_limit_rps > 0.0 {
            args.rate_limit_burst.clamp(5, 20)
        } else {
            20
        },
        args.trusted_proxy_ips.clone(),
    ));
    let shutting_down = Arc::new(AtomicBool::new(false));
    let shutdown_token = CancellationToken::new();

    let pty = PtyManager::new();
    let store_backend = store.backend_name();
    let notifications_enabled = notifier.is_enabled();
    let s3_cfg = match (
        args.s3_bucket.as_deref().map(str::trim).filter(|v| !v.is_empty()),
        args.s3_access_key.as_deref().map(str::trim).filter(|v| !v.is_empty()),
        args.s3_secret_key.as_deref().map(str::trim).filter(|v| !v.is_empty()),
    ) {
        (Some(bucket), Some(access_key), Some(secret_key)) => Some(S3ArtifactConfig {
            endpoint: args
                .s3_endpoint
                .as_deref()
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(ToString::to_string),
            region: args.s3_region.clone(),
            bucket: bucket.to_string(),
            prefix: args.s3_prefix.clone(),
            access_key: access_key.to_string(),
            secret_key: secret_key.to_string(),
        }),
        _ => None,
    };
    let artifact_store = Arc::new(ArtifactStore::new(
        artifacts_base_dir,
        k8s_pvc_mount_path.is_some(),
        s3_cfg,
    )?);

    let local_control_plane_url = {
        let host_str = if args.host.is_unspecified() {
            "127.0.0.1".to_string()
        } else if args.host.is_ipv6() {
            format!("[{}]", args.host)
        } else {
            args.host.to_string()
        };
        format!("http://{}:{}", host_str, args.port)
    };

    let resolved_control_plane_url = args
        .control_plane_url
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(ToString::to_string)
        .or_else(|| public_url.clone())
        .unwrap_or_else(|| local_control_plane_url.clone());

    let worker_tls = crate::tls::ClientTlsOptions::new(args.ca_cert.clone(), args.tls_insecure);

    let node_fleet = NodeFleet::new(
        store.clone(),
        Arc::clone(&settings),
        Arc::clone(&redactor),
        resolved_control_plane_url.clone(),
        args.data_dir.join("node-workspaces"),
    );

    let runner: Arc<dyn JobRunner> = match args.runner {
        RunnerMode::K8s => base_runner.expect("k8s runner initialized"),
        RunnerMode::Nodes => HybridFleetRunner::new(Arc::clone(&node_fleet), None, true),
        RunnerMode::Local
        | RunnerMode::Container
        | RunnerMode::Docker
        | RunnerMode::Podman
        | RunnerMode::Slurm => {
            HybridFleetRunner::new(Arc::clone(&node_fleet), base_runner, false)
        }
    };

    let slurm_cli_defaults = crate::settings::ResolvedSlurmClusterConfig {
        public: burl_core::SlurmClusterConfigPublic {
            enabled: args.runner == RunnerMode::Slurm,
            transport: burl_core::SlurmTransport::Local,
            partition: args.slurm_partition.clone(),
            account: args.slurm_account.clone(),
            qos: args.slurm_qos.clone(),
            time_limit: args.slurm_time_limit.clone(),
            mem: args.slurm_mem.clone(),
            cpus: args.slurm_cpus,
            gpus: args.slurm_gpus.clone(),
            gres: args.slurm_gres.clone(),
            container_image: args.slurm_container_image.clone(),
            container_runtime: args.slurm_container_runtime.clone(),
            extra_sbatch_args: args.slurm_sbatch_arg.clone(),
            sbatch_bin: args.slurm_sbatch_bin.clone(),
            squeue_bin: args.slurm_squeue_bin.clone(),
            sacct_bin: args.slurm_sacct_bin.clone(),
            scancel_bin: args.slurm_scancel_bin.clone(),
            ..Default::default()
        },
        ssh_private_key_pem: None,
    };
    let slurm_cluster =
        crate::slurm_cluster::SlurmClusterService::new(Arc::clone(&settings), slurm_cli_defaults);

    let manager = JobManager::new(
        store.clone(),
        runner,
        Arc::clone(&pty),
        notifier,
        Arc::clone(&redactor),
        JobManagerConfig {
            runner_name,
            local_runner,
            container_runner,
            k8s_pvc_mount_path: k8s_pvc_mount_path.clone(),
            default_repo_path: default_repo.clone(),
            repos_dir: repos_dir.clone(),
            projects_dir: projects_dir.clone(),
            layout: Arc::clone(&layout),
            multi_user_mode,
            default_visibility,
            ephemeral_job_home: args.ephemeral_job_home,
            disable_host_lsp: args.disable_host_lsp,
            allowed_repo_roots,
            settings: Arc::clone(&settings),
            provider_auth: Arc::clone(&provider_auth),
            max_concurrent_jobs: args.max_concurrent_jobs,
            max_concurrent_jobs_per_user: args.max_concurrent_jobs_per_user,
            max_queued_jobs_per_user: args.max_queued_jobs_per_user,
            default_max_turns: args.default_max_turns,
            default_max_cost_usd: args.default_max_cost_usd,
            audit: Arc::clone(&audit),
            max_job_age,
            max_audit_age,
            max_jobs: args.max_jobs,
            metrics: Arc::clone(&metrics),
            control_plane_url: resolved_control_plane_url,
            local_control_plane_url,
            worker_tls,
            node_fleet: Some(Arc::clone(&node_fleet)),
            slurm_cluster: Arc::clone(&slurm_cluster),
        },
    );

    match settings.get_job_limits().await {
        Ok(job_limits) => manager.apply_job_limits(job_limits),
        Err(e) => warn!(error = %e, "failed loading persisted job_limits setting; using CLI defaults"),
    }
    // Eagerly validate any persisted workspace_location at startup so broken paths log immediately.
    let _ = manager.effective_default_repo_path().await;

    manager.reconcile_on_startup().await?;
    manager.start_cluster_sync();

    let pipelines = PipelineManager::new(
        store,
        Arc::clone(&manager),
        Arc::clone(&settings),
        Arc::clone(&artifact_store),
        Arc::clone(&redactor),
    );
    pipelines.reconcile_on_startup().await?;
    pipelines.spawn_cron_scheduler(shutdown_token.clone());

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

    let preview_allow_ranges = match args.preview_allow_ports.as_deref() {
        Some(spec) => PreviewPolicy::parse_port_ranges(spec)?,
        None => Vec::new(),
    };
    let preview_policy = PreviewPolicy::new(!args.disable_preview, args.port, preview_allow_ranges)
        .with_isolation(args.preview_domain.clone(), args.preview_port);
    let preview_client = build_preview_http_client();
    let preview_signing_secret = settings.derive_preview_signing_secret();
    let preview_tickets = Arc::new(PreviewTicketStore::with_signing_secret(
        &preview_signing_secret,
    ));
    let max_user_storage_bytes = args
        .max_user_storage_mb
        .filter(|&mb| mb > 0)
        .map(|mb| mb.saturating_mul(1024 * 1024));
    let lsp_semaphore = Arc::new(tokio::sync::Semaphore::new(16));

    let mut frame_src = String::from("'self'");
    if let Some(ref dom) = preview_policy.preview_domain {
        frame_src.push_str(&format!(" https://*.{dom} http://*.{dom}"));
    }
    if let Some(pport) = preview_policy.preview_port {
        frame_src.push_str(&format!(" http://*:{pport} https://*:{pport}"));
    }
    let csp_str = format!(
        "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: https:; font-src 'self' data:; connect-src 'self' ws: wss:; frame-src {frame_src}; frame-ancestors 'none'; base-uri 'self'; form-action 'self'"
    );
    let csp_header = HeaderValue::from_str(&csp_str).unwrap_or_else(|_| {
        HeaderValue::from_static(
            "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: https:; font-src 'self' data:; connect-src 'self' ws: wss:; frame-src 'self'; frame-ancestors 'none'; base-uri 'self'; form-action 'self'",
        )
    });

    let forge = ForgeService::new(manager.store().clone(), Arc::clone(&settings), Arc::clone(&manager))?;
    let presence = PresenceTracker::new();
    let state = AppState {
        manager: Arc::clone(&manager),
        settings: Arc::clone(&settings),
        provider_auth: Arc::clone(&provider_auth),
        pty: Arc::clone(&pty),
        metrics,
        rate_limiter,
        auth_rate_limiter,
        shutting_down: Arc::clone(&shutting_down),
        shutdown_token: shutdown_token.clone(),
        metrics_public: args.metrics_public,
        auth_token: token.clone(),
        trusted_auth_header: trusted_auth_header.clone(),
        trusted_proxy_ips: Arc::new(args.trusted_proxy_ips.clone()),
        allowed_origins: Arc::new(allowed_origins.clone()),
        is_loopback_bind: args.host.is_loopback(),
        oidc: oidc_service.clone(),
        local_auth_enabled,
        password_auth_active,
        presence,
        public_url: public_url.clone(),
        session_ttl_secs,
        default_user_role,
        pipelines,
        forge,
        preview_policy: preview_policy.clone(),
        preview_client,
        preview_tickets,
        lsp_semaphore,
        webpush,
        node_fleet,
        slurm_cluster,
        layout: Arc::clone(&layout),
        multi_user_mode,
        default_visibility,
        ephemeral_job_home: args.ephemeral_job_home,
        disable_host_lsp: args.disable_host_lsp,
        max_user_storage_bytes,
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
        .nest("/api/v1", api::router(state.clone()))
        .fallback(assets::static_handler)
        .layer(middleware::from_fn_with_state(
            csp_header,
            security_headers_middleware,
        ))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            api::preview_domain_dispatch_middleware,
        ))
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
                Method::PATCH,
                Method::DELETE,
                Method::OPTIONS,
            ])
            .allow_headers([header::AUTHORIZATION, header::CONTENT_TYPE])
            .allow_credentials(true);
        app = app.layer(cors);
    }

    let addr = SocketAddr::new(args.host, args.port);
    let listener = tokio::net::TcpListener::bind(addr).await?;

    let preview_port_listener = if let Some(pport) = preview_policy.preview_port {
        let paddr = SocketAddr::new(args.host, pport);
        let plistener = tokio::net::TcpListener::bind(paddr).await?;
        info!(
            "Burl isolated live-preview server listening on http://{paddr}"
        );
        Some((plistener, api::preview_port_router(state.clone())))
    } else {
        None
    };

    info!("Burl server listening on http://{addr}");
    info!(
        mode = preview_policy.isolation_mode(),
        preview_domain = ?preview_policy.preview_domain,
        preview_port = ?preview_policy.preview_port,
        "Live app preview isolation configured"
    );
    info!(
        "Runner: {runner_name} · Store: {store_backend} · Notifications: {notifications_enabled} · Max concurrency: {}",
        if args.max_concurrent_jobs == 0 {
            "unlimited".to_string()
        } else {
            args.max_concurrent_jobs.to_string()
        }
    );
    info!("Default repository path: {}", default_repo.display());
    info!(
        "Virtual home drives ({auth_storage_kind}): {} · Projects root: {} · Ephemeral job home: {} · Default visibility: {}",
        home_drives_dir.display(),
        projects_dir.display(),
        args.ephemeral_job_home,
        default_visibility.as_str()
    );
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
    if token.is_some() || trusted_auth_header.is_some() || oidc_service.is_some() {
        info!(
            bearer = token.is_some(),
            oidc = oidc_service.is_some(),
            oidc_provider = oidc_service.as_ref().map(|o| o.config().provider_name.as_str()),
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

    let preview_shutdown = shutdown_token.clone();
    let preview_handle = preview_port_listener.map(|(plistener, papp)| {
        tokio::spawn(async move {
            let _ = axum::serve(
                plistener,
                papp.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .with_graceful_shutdown(async move {
                preview_shutdown.cancelled().await;
            })
            .await;
        })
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

    if let Some(ph) = preview_handle {
        let _ = tokio::time::timeout(grace, ph).await;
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

/// Migrates legacy flat managed project directories (`<projects-dir>/<slug>`) into
/// per-user (`users/<uid>/<slug>`) or `shared/<slug>` roots and updates `projects.workspace_path`.
async fn migrate_legacy_projects(store: &JobStore, layout: &DataLayout) -> usize {
    let Ok(projects) = store.list_projects().await else {
        return 0;
    };
    let Ok(projects_root_canon) = std::fs::canonicalize(layout.projects_dir()) else {
        return 0;
    };

    let mut migrated = 0usize;
    for proj in projects {
        if proj.source_kind == ProjectSourceKind::LocalPath {
            continue;
        }
        let src = PathBuf::from(&proj.workspace_path);
        if !src.is_dir() {
            continue;
        }
        let Ok(src_canon) = std::fs::canonicalize(&src) else {
            continue;
        };
        if src_canon.parent() != Some(projects_root_canon.as_path()) {
            continue;
        }
        let is_private = proj.visibility == JobVisibility::Private;
        let dst_parent = layout.projects_dir_for_visibility(proj.created_by, is_private);
        if is_private {
            if let Err(e) = burl_core::ensure_private_dir(&dst_parent) {
                warn!(project_id = %proj.id, error = %e, "failed creating per-user projects dir during migration");
                continue;
            }
        } else if let Err(e) = std::fs::create_dir_all(&dst_parent) {
            warn!(project_id = %proj.id, error = %e, "failed creating shared projects dir during migration");
            continue;
        }
        let dst = dst_parent.join(&proj.slug);
        if dst.exists() {
            continue;
        }
        if let Err(e) = burl_core::move_managed_dir(&src_canon, &dst) {
            warn!(
                project_id = %proj.id,
                from = %src_canon.display(),
                to = %dst.display(),
                error = %e,
                "could not migrate legacy project directory; leaving in place"
            );
            continue;
        }
        let final_path = std::fs::canonicalize(&dst).unwrap_or(dst);
        let final_str = final_path.display().to_string();
        match store.update_project_workspace_path(proj.id, &final_str).await {
            Ok(_) => migrated += 1,
            Err(e) => {
                warn!(
                    project_id = %proj.id,
                    error = %e,
                    "failed updating migrated project workspace_path in store; rolling back move"
                );
                let _ = burl_core::move_managed_dir(&final_path, &src_canon);
            }
        }
    }
    migrated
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

    #[tokio::test]
    async fn migrates_legacy_flat_projects_into_user_and_shared_roots() {
        let tmp = std::env::temp_dir().join(format!("burl-proj-mig-{}", uuid::Uuid::new_v4()));
        let layout = DataLayout::new(
            tmp.join("data"),
            None,
            None,
            None,
            None,
            None,
            None,
        );
        layout.ensure_base_dirs().unwrap();

        let store = JobStore::connect_sqlite(&layout.sqlite_db_path())
            .await
            .unwrap();

        let alice = uuid::Uuid::new_v4();
        let legacy_private = layout.projects_dir().join("alice-app");
        let legacy_shared = layout.projects_dir().join("team-app");
        let external_local = tmp.join("external-local-repo");
        std::fs::create_dir_all(&legacy_private).unwrap();
        std::fs::create_dir_all(&legacy_shared).unwrap();
        std::fs::create_dir_all(&external_local).unwrap();
        std::fs::write(legacy_private.join("hello.txt"), "private").unwrap();

        let now = chrono::Utc::now();
        let p_priv = burl_core::Project {
            id: uuid::Uuid::new_v4(),
            slug: "alice-app".into(),
            name: "Alice App".into(),
            description: None,
            source_kind: ProjectSourceKind::Upload,
            repo_url: None,
            default_branch: Some("main".into()),
            workspace_path: legacy_private.display().to_string(),
            visibility: JobVisibility::Private,
            created_by: Some(alice),
            created_by_name: Some("Alice".into()),
            created_at: now,
            updated_at: now,
        };
        let p_shared = burl_core::Project {
            id: uuid::Uuid::new_v4(),
            slug: "team-app".into(),
            name: "Team App".into(),
            description: None,
            source_kind: ProjectSourceKind::Upload,
            repo_url: None,
            default_branch: Some("main".into()),
            workspace_path: legacy_shared.display().to_string(),
            visibility: JobVisibility::Shared,
            created_by: Some(alice),
            created_by_name: Some("Alice".into()),
            created_at: now,
            updated_at: now,
        };
        let p_local = burl_core::Project {
            id: uuid::Uuid::new_v4(),
            slug: "ext".into(),
            name: "Ext".into(),
            description: None,
            source_kind: ProjectSourceKind::LocalPath,
            repo_url: None,
            default_branch: Some("main".into()),
            workspace_path: external_local.display().to_string(),
            visibility: JobVisibility::Private,
            created_by: Some(alice),
            created_by_name: Some("Alice".into()),
            created_at: now,
            updated_at: now,
        };

        store.create_project(&p_priv).await.unwrap();
        store.create_project(&p_shared).await.unwrap();
        store.create_project(&p_local).await.unwrap();

        let migrated = migrate_legacy_projects(&store, &layout).await;
        assert_eq!(migrated, 2);

        let got_priv = store.get_project(p_priv.id).await.unwrap().unwrap();
        let got_shared = store.get_project(p_shared.id).await.unwrap().unwrap();
        let got_local = store.get_project(p_local.id).await.unwrap().unwrap();

        assert!(PathBuf::from(&got_priv.workspace_path)
            .starts_with(std::fs::canonicalize(layout.user_projects_dir(alice)).unwrap()));
        assert!(PathBuf::from(&got_priv.workspace_path)
            .join("hello.txt")
            .is_file());
        assert!(PathBuf::from(&got_shared.workspace_path)
            .starts_with(std::fs::canonicalize(layout.shared_projects_dir()).unwrap()));
        assert_eq!(got_local.workspace_path, external_local.display().to_string());

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
