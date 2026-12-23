use crate::pty::{PtyManager, PtySession};
use crate::LocalSandboxArg;
use anyhow::{bail, Context, Result};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use burl_core::{
    normalize_runner_tags, ContainerExecSpec, JobRunner, LaunchSpec, NodeToServer, RemoteTerminal,
    RunSpec, ServerToNode, WorkspaceHandle, CONTROL_PLANE_SECRET_ENVS,
};
use burl_runner_container::{ContainerEngine, ContainerRunner, ContainerRunnerConfig};
use burl_runner_local::{LocalSandboxConfig, LocalWorktreeRunner};
use clap::{Parser, ValueEnum};
use futures_util::{SinkExt, StreamExt};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::sync::{mpsc, RwLock};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_util::sync::CancellationToken;
use tracing::{debug, error, info, warn};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum NodeExecutor {
    Local,
    Container,
    Docker,
    Podman,
}

impl NodeExecutor {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Container => "container",
            Self::Docker => "docker",
            Self::Podman => "podman",
        }
    }
}

#[derive(Parser, Debug, Clone)]
pub struct NodeArgs {
    /// Burl control-plane base URL (e.g. https://burl.internal or http://10.0.0.5:3080)
    #[arg(long, env = "BURL_URL")]
    pub url: String,

    /// Node enrollment token generated in Settings -> Compute Nodes (`burl_node_...`)
    #[arg(long, env = "BURL_NODE_TOKEN")]
    pub token: String,

    /// Comma-separated capability tags advertised by this compute node (e.g. `linux,amd64,gpu,rust`)
    #[arg(long, env = "BURL_NODE_TAGS", value_delimiter = ',')]
    pub tags: Vec<String>,

    /// Job execution backend on this node: `local`, `container` (auto-detected Docker/Podman), `docker`, or `podman`
    #[arg(long, env = "BURL_NODE_EXECUTOR", value_enum, default_value_t = NodeExecutor::Local)]
    pub executor: NodeExecutor,

    /// Per-job Linux user+mount+PID namespace sandbox when `--executor local`: `auto`, `bwrap`, or `none`
    #[arg(long, env = "BURL_LOCAL_SANDBOX", value_enum, default_value_t = LocalSandboxArg::Auto)]
    pub local_sandbox: LocalSandboxArg,

    /// Optional comma-separated extra host paths exposed read-only inside local `bwrap` sandboxes
    #[arg(long, env = "BURL_LOCAL_SANDBOX_RO_BINDS", value_delimiter = ',')]
    pub local_sandbox_ro_bind: Vec<PathBuf>,

    /// Expose host GPU devices (`/dev/dri`, `/dev/kfd`, `/dev/nvidia*`) inside local `bwrap` sandboxes
    #[arg(long, env = "BURL_LOCAL_SANDBOX_GPU", default_value_t = false)]
    pub local_sandbox_gpu: bool,

    /// Optional cgroup v2 memory limit for local `bwrap` sandboxes via `systemd-run --user --scope` (e.g. `4G`, `2048M`)
    #[arg(long, env = "BURL_LOCAL_SANDBOX_MEMORY")]
    pub local_sandbox_memory: Option<String>,

    /// Optional cgroup v2 CPU limit (in cores) for local `bwrap` sandboxes via `systemd-run --user --scope` (e.g. `2` -> `CPUQuota=200%`)
    #[arg(long, env = "BURL_LOCAL_SANDBOX_CPUS")]
    pub local_sandbox_cpus: Option<f64>,

    /// Optional cgroup v2 PID/task limit for local `bwrap` sandboxes via `systemd-run --user --scope` (e.g. `512`)
    #[arg(long, env = "BURL_LOCAL_SANDBOX_PIDS")]
    pub local_sandbox_pids: Option<u32>,

    /// Maximum number of concurrent jobs accepted by this compute node
    #[arg(long, env = "BURL_NODE_MAX_JOBS", default_value_t = 4)]
    pub max_jobs: u32,

    /// Directory on this node for cloned repositories, worktrees, and synced git bundles
    #[arg(long, env = "BURL_NODE_DATA_DIR", default_value = ".burl-node-data")]
    pub data_dir: PathBuf,

    /// Default OCI container image when `--executor container` (`docker`/`podman`) is used
    #[arg(
        long,
        env = "BURL_CONTAINER_IMAGE",
        default_value = "ghcr.io/burl-dev/burl-agent:latest"
    )]
    pub container_image: String,

    /// Optional explicit container CLI binary override (e.g. `nerdctl`, `/usr/bin/podman`)
    #[arg(long, env = "BURL_CONTAINER_CLI")]
    pub container_cli: Option<String>,

    /// Optional container network mode (e.g. `bridge`, `none`, or custom network)
    #[arg(long, env = "BURL_CONTAINER_NETWORK")]
    pub container_network: Option<String>,

    /// Optional container memory limit passed to `--memory` (e.g. `4g`)
    #[arg(long, env = "BURL_CONTAINER_MEMORY")]
    pub container_memory: Option<String>,

    /// Optional container CPU limit passed to `--cpus` (e.g. `2`)
    #[arg(long, env = "BURL_CONTAINER_CPUS")]
    pub container_cpus: Option<String>,

    /// Maximum PIDs inside each agent container (`--pids-limit`)
    #[arg(long, env = "BURL_CONTAINER_PIDS_LIMIT", default_value_t = 512)]
    pub container_pids_limit: u32,

    /// Optional SELinux bind-mount relabel suffix (`Z` or `z`)
    #[arg(long, env = "BURL_CONTAINER_SELINUX_RELABEL")]
    pub container_selinux_relabel: Option<String>,

    /// Disable automatic `--userns=keep-id` when using `--executor podman`
    #[arg(long, env = "BURL_PODMAN_NO_USERNS_KEEP_ID", default_value_t = false)]
    pub podman_no_userns_keep_id: bool,

    /// Opt-in to adding `--add-host=host.docker.internal:host-gateway` to agent containers
    #[arg(long, env = "BURL_CONTAINER_ADD_HOST_GATEWAY", default_value_t = false)]
    pub container_add_host_gateway: bool,

    /// Optional PEM CA certificate file for verifying the control-plane TLS certificate
    #[arg(long, env = "BURL_CA_CERT")]
    pub ca_cert: Option<PathBuf>,

    /// Skip TLS certificate verification when connecting to a self-signed control plane
    #[arg(long = "insecure", env = "BURL_TLS_INSECURE", default_value_t = false)]
    pub insecure: bool,
}

enum NodePtyHandle {
    Local(Arc<PtySession>),
    Remote {
        input_tx: mpsc::Sender<Vec<u8>>,
        resize_tx: mpsc::Sender<(u16, u16)>,
    },
}

struct NodeRuntime {
    control_plane_url: String,
    tls: crate::tls::ClientTlsOptions,
    data_dir: PathBuf,
    executor: NodeExecutor,
    runner: Arc<dyn JobRunner>,
    local_runner: Option<Arc<LocalWorktreeRunner>>,
    pty: Arc<PtyManager>,
    http: reqwest::Client,
    workspaces: RwLock<HashMap<Uuid, WorkspaceHandle>>,
    active_jobs: RwLock<HashSet<Uuid>>,
    ptys: RwLock<HashMap<Uuid, NodePtyHandle>>,
}

impl NodeRuntime {
    fn rewrite_url_for_node(&self, candidate: &str) -> String {
        let trimmed = candidate.trim();
        if trimmed.is_empty() {
            return self.control_plane_url.clone();
        }
        if let Ok(parsed) = reqwest::Url::parse(trimmed) {
            let is_loopback = parsed
                .host_str()
                .is_some_and(|h| matches!(h, "127.0.0.1" | "localhost" | "::1" | "0.0.0.0"));
            if is_loopback {
                let mut rebuilt = self.control_plane_url.trim_end_matches('/').to_string();
                rebuilt.push_str(parsed.path());
                if let Some(q) = parsed.query() {
                    rebuilt.push('?');
                    rebuilt.push_str(q);
                }
                return rebuilt;
            }
        }
        trimmed.to_string()
    }

    fn normalize_control_plane_env(&self, env: &mut HashMap<String, String>) {
        if let Some(existing) = env.get("BURL_CONTROL_PLANE_URL").cloned() {
            let rewritten = self.rewrite_url_for_node(&existing);
            env.insert("BURL_CONTROL_PLANE_URL".to_string(), rewritten);
        }
        if self.tls.insecure && !env.contains_key("BURL_TLS_INSECURE") {
            env.insert("BURL_TLS_INSECURE".to_string(), "true".to_string());
        }
        if let Some(ca_path) = self.tls.ca_cert.as_deref() {
            if !env.contains_key("BURL_CA_CERT") {
                env.insert(
                    "BURL_CA_CERT".to_string(),
                    ca_path.display().to_string(),
                );
            }
        }
    }
}

pub async fn cmd_node(args: NodeArgs) -> Result<()> {
    let base_url = args.url.trim().trim_end_matches('/').to_string();
    if base_url.is_empty() {
        bail!("--url (BURL_URL) cannot be empty");
    }
    let token = args.token.trim().to_string();
    if token.is_empty() {
        bail!("--token (BURL_NODE_TOKEN) cannot be empty");
    }

    std::fs::create_dir_all(&args.data_dir)
        .with_context(|| format!("failed creating node data dir {}", args.data_dir.display()))?;
    let worktrees_dir = args.data_dir.join("worktrees");
    std::fs::create_dir_all(&worktrees_dir)?;

    let (runner, local_runner, container_cli): (
        Arc<dyn JobRunner>,
        Option<Arc<LocalWorktreeRunner>>,
        Option<String>,
    ) = match args.executor {
        NodeExecutor::Local => {
            let sandbox_cfg = LocalSandboxConfig {
                mode: args.local_sandbox.into(),
                extra_ro_binds: args
                    .local_sandbox_ro_bind
                    .iter()
                    .filter(|p| !p.as_os_str().is_empty())
                    .cloned()
                    .collect(),
                allow_gpu: args.local_sandbox_gpu,
                ephemeral_home: false,
                limits: burl_runner_local::LocalSandboxLimits {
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
            )?);
            let cli = if lr.container_cli_available() {
                detect_container_cli_name()
            } else {
                None
            };
            (Arc::clone(&lr) as Arc<dyn JobRunner>, Some(lr), cli)
        }
        NodeExecutor::Container | NodeExecutor::Docker | NodeExecutor::Podman => {
            let cli_binary = args
                .container_cli
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let engine = match args.executor {
                NodeExecutor::Podman => ContainerEngine::Podman,
                NodeExecutor::Docker => ContainerEngine::Docker,
                NodeExecutor::Container => ContainerEngine::detect(cli_binary.as_deref()),
                NodeExecutor::Local => unreachable!(),
            };
            let cfg = ContainerRunnerConfig {
                engine,
                cli_binary,
                image: args.container_image.clone(),
                worktree_root: worktrees_dir,
                network: args
                    .container_network
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string),
                memory_limit: args
                    .container_memory
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string),
                cpu_limit: args
                    .container_cpus
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string),
                pids_limit: (args.container_pids_limit > 0).then_some(args.container_pids_limit),
                selinux_relabel: args
                    .container_selinux_relabel
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string),
                podman_userns_keep_id: !args.podman_no_userns_keep_id,
                add_host_gateway: args.container_add_host_gateway,
                artifacts_dir: Some(args.data_dir.join("artifacts")),
                auth_store_dir: Some(args.data_dir.join("provider-auth")),
                home_drives_dir: Some(args.data_dir.join("homes")),
                ephemeral_home: false,
            };
            let cr = Arc::new(ContainerRunner::new(cfg)?);
            let ver = cr.verify_cli().await?;
            let cli_name = cr.cli_bin().to_string();
            info!(
                executor = args.executor.as_str(),
                cli = %cli_name,
                version = %ver,
                image = %args.container_image,
                "initialized compute node container executor"
            );
            (cr as Arc<dyn JobRunner>, None, Some(cli_name))
        }
    };

    let tls_opts = crate::tls::ClientTlsOptions::new(args.ca_cert.clone(), args.insecure);
    let http = crate::tls::configure_reqwest_tls(
        reqwest::Client::builder().timeout(Duration::from_secs(180)),
        &tls_opts,
    )?
    .build()
    .context("failed building node HTTP client")?;

    let local_sandbox_active = local_runner
        .as_ref()
        .is_some_and(|lr| lr.sandbox_active());

    let runtime = Arc::new(NodeRuntime {
        control_plane_url: base_url.clone(),
        tls: tls_opts.clone(),
        data_dir: args.data_dir.clone(),
        executor: args.executor,
        runner,
        local_runner,
        pty: PtyManager::new(),
        http,
        workspaces: RwLock::new(HashMap::new()),
        active_jobs: RwLock::new(HashSet::new()),
        ptys: RwLock::new(HashMap::new()),
    });

    let os = std::env::consts::OS.to_string();
    let arch = normalize_arch_tag(std::env::consts::ARCH).to_string();
    let hostname = detect_hostname();
    let available_agents: Vec<String> = burl_agent::list_presets()
        .into_iter()
        .filter(|a| a.available)
        .map(|a| a.kind.as_str().to_string())
        .collect();

    let mut advertised_tags = normalize_runner_tags(&args.tags);
    for auto_tag in [
        os.clone(),
        arch.clone(),
        args.executor.as_str().to_string(),
    ] {
        if !advertised_tags.contains(&auto_tag) {
            advertised_tags.push(auto_tag);
        }
    }
    if local_sandbox_active && !advertised_tags.iter().any(|t| t == "sandbox:bwrap") {
        advertised_tags.push("sandbox:bwrap".to_string());
    }

    let shutdown = CancellationToken::new();
    let shutdown_sig = shutdown.clone();
    tokio::spawn(async move {
        let ctrl_c = async {
            let _ = tokio::signal::ctrl_c().await;
        };
        #[cfg(unix)]
        let terminate = async {
            if let Ok(mut sig) =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            {
                sig.recv().await;
            }
        };
        #[cfg(not(unix))]
        let terminate = std::future::pending::<()>();

        tokio::select! {
            _ = ctrl_c => {}
            _ = terminate => {}
        }
        info!("received shutdown signal; disconnecting compute node…");
        shutdown_sig.cancel();
    });

    let ws_url = crate::cli::build_ws_url(&base_url, "/api/v1/nodes/connect", &[])?;
    let mut backoff_secs: u64 = 1;

    info!(
        control_plane = %base_url,
        executor = args.executor.as_str(),
        max_jobs = args.max_jobs.max(1),
        tags = %advertised_tags.join(","),
        hostname = %hostname,
        "starting Burl compute node daemon"
    );

    loop {
        if shutdown.is_cancelled() {
            break;
        }

        let mut req = ws_url
            .clone()
            .into_client_request()
            .context("failed building node WebSocket request")?;
        let auth_val = HeaderValue::from_str(&format!("Bearer {token}"))
            .context("invalid node token header")?;
        req.headers_mut().insert("Authorization", auth_val);

        match crate::tls::connect_ws_async(req, &tls_opts).await {
            Ok((ws_stream, _)) => {
                backoff_secs = 1;
                info!(url = %base_url, "connected to Burl control plane");
                let hello = NodeToServer::Hello {
                    hostname: hostname.clone(),
                    os: os.clone(),
                    arch: arch.clone(),
                    version: env!("CARGO_PKG_VERSION").to_string(),
                    executor: args.executor.as_str().to_string(),
                    container_cli: container_cli.clone(),
                    available_agents: available_agents.clone(),
                    tags: advertised_tags.clone(),
                    max_concurrency: Some(args.max_jobs.max(1)),
                    active_job_ids: runtime.active_jobs.read().await.iter().copied().collect(),
                };
                if let Err(e) =
                    run_node_session(Arc::clone(&runtime), ws_stream, hello, shutdown.clone()).await
                {
                    warn!(error = %e, "compute node session ended with error");
                }
            }
            Err(e) => {
                warn!(
                    error = %e,
                    retry_in_secs = backoff_secs,
                    "failed connecting to Burl control plane; will retry"
                );
            }
        }

        if shutdown.is_cancelled() {
            break;
        }

        tokio::select! {
            _ = shutdown.cancelled() => break,
            _ = tokio::time::sleep(Duration::from_secs(backoff_secs)) => {}
        }
        backoff_secs = (backoff_secs * 2).min(30);
    }

    info!("Burl compute node stopped");
    Ok(())
}

async fn run_node_session<S>(
    runtime: Arc<NodeRuntime>,
    ws_stream: tokio_tungstenite::WebSocketStream<S>,
    hello: NodeToServer,
    shutdown: CancellationToken,
) -> Result<()>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let (mut ws_tx, mut ws_rx) = ws_stream.split();
    let (out_tx, mut out_rx) = mpsc::channel::<NodeToServer>(512);

    out_tx
        .send(hello)
        .await
        .map_err(|_| anyhow::anyhow!("outbound queue closed"))?;

    let mut heartbeat = tokio::time::interval(Duration::from_secs(20));
    heartbeat.tick().await;

    loop {
        tokio::select! {
            _ = shutdown.cancelled() => {
                let _ = ws_tx.send(WsMessage::Close(None)).await;
                break;
            }
            _ = heartbeat.tick() => {
                let active_job_ids: Vec<Uuid> = runtime.active_jobs.read().await.iter().copied().collect();
                let _ = out_tx.send(NodeToServer::Heartbeat { active_job_ids }).await;
            }
            maybe_msg = out_rx.recv() => {
                let Some(msg) = maybe_msg else { break };
                let raw = serde_json::to_string(&msg)?;
                if ws_tx.send(WsMessage::Text(raw.into())).await.is_err() {
                    break;
                }
            }
            incoming = ws_rx.next() => {
                match incoming {
                    Some(Ok(WsMessage::Text(raw))) => {
                        match serde_json::from_str::<ServerToNode>(&raw) {
                            Ok(cmd) => {
                                dispatch_server_command(Arc::clone(&runtime), out_tx.clone(), cmd).await;
                            }
                            Err(e) => {
                                warn!(error = %e, "ignoring unrecognized ServerToNode frame");
                            }
                        }
                    }
                    Some(Ok(WsMessage::Ping(payload))) => {
                        if ws_tx.send(WsMessage::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(WsMessage::Close(_))) | None => break,
                    Some(Err(e)) => {
                        return Err(anyhow::anyhow!("WebSocket read error: {e}"));
                    }
                    _ => {}
                }
            }
        }
    }

    Ok(())
}

async fn dispatch_server_command(
    runtime: Arc<NodeRuntime>,
    out_tx: mpsc::Sender<NodeToServer>,
    cmd: ServerToNode,
) {
    match cmd {
        ServerToNode::Welcome {
            node_id,
            node_name,
            effective_tags,
            max_concurrency,
        } => {
            info!(
                node_id = %node_id,
                node_name = %node_name,
                tags = %effective_tags.join(","),
                max_concurrency,
                "enrolled and ready to accept jobs"
            );
        }
        ServerToNode::Ping => {
            let _ = out_tx.send(NodeToServer::Pong).await;
        }
        ServerToNode::ProvisionJob {
            req_id,
            job_id,
            repo_url,
            repo_path,
            base_branch,
            bundle_download_url,
            bundle_token,
        } => {
            tokio::spawn(async move {
                let res = handle_provision_job(
                    &runtime,
                    job_id,
                    repo_url,
                    repo_path,
                    base_branch,
                    bundle_download_url,
                    bundle_token,
                )
                .await;
                let frame = match res {
                    Ok(handle) => {
                        let path_str = handle.path.display().to_string();
                        let branch = handle.branch.clone();
                        let is_worktree = handle.is_worktree;
                        let note = handle.note.clone();
                        runtime.workspaces.write().await.insert(job_id, handle);
                        NodeToServer::ProvisionResult {
                            req_id,
                            ok: true,
                            workspace_path: Some(path_str),
                            branch,
                            is_worktree,
                            note,
                            error: None,
                        }
                    }
                    Err(e) => NodeToServer::ProvisionResult {
                        req_id,
                        ok: false,
                        workspace_path: None,
                        branch: None,
                        is_worktree: false,
                        note: None,
                        error: Some(e.to_string()),
                    },
                };
                let _ = out_tx.send(frame).await;
            });
        }
        ServerToNode::StartJob {
            job_id,
            workspace_path,
            mut program,
            args,
            mut env,
            cwd,
        } => {
            tokio::spawn(async move {
                runtime.active_jobs.write().await.insert(job_id);
                runtime.normalize_control_plane_env(&mut env);

                if program == "burl" && runtime.executor == NodeExecutor::Local {
                    if let Ok(exe) = std::env::current_exe() {
                        program = exe.display().to_string();
                    }
                }

                let handle = {
                    let existing = runtime.workspaces.read().await.get(&job_id).cloned();
                    existing.unwrap_or(WorkspaceHandle {
                        job_id,
                        path: PathBuf::from(&workspace_path),
                        repo_root: None,
                        base_branch: None,
                        branch: None,
                        is_worktree: false,
                        note: None,
                    })
                };

                let launch = LaunchSpec {
                    program,
                    args,
                    env,
                    cwd: if cwd.trim().is_empty() {
                        handle.path.clone()
                    } else {
                        PathBuf::from(cwd)
                    },
                };

                match runtime.runner.start(&handle, launch).await {
                    Ok(mut running) => {
                        let out_stream = out_tx.clone();
                        let pump = tokio::spawn(async move {
                            while let Some(chunk) = running.output_rx.recv().await {
                                if out_stream
                                    .send(NodeToServer::JobOutput {
                                        job_id,
                                        stream: chunk.stream,
                                        line: chunk.line,
                                    })
                                    .await
                                    .is_err()
                                {
                                    break;
                                }
                            }
                        });

                        let exit = running.exit_rx.await;
                        let _ = pump.await;
                        runtime.active_jobs.write().await.remove(&job_id);

                        let frame = match exit {
                            Ok(Ok(code)) => NodeToServer::JobExited {
                                job_id,
                                exit_code: code,
                                error: None,
                            },
                            Ok(Err(e)) => NodeToServer::JobExited {
                                job_id,
                                exit_code: None,
                                error: Some(e.to_string()),
                            },
                            Err(_) => NodeToServer::JobExited {
                                job_id,
                                exit_code: None,
                                error: Some("job process channel dropped".to_string()),
                            },
                        };
                        let _ = out_tx.send(frame).await;
                    }
                    Err(e) => {
                        runtime.active_jobs.write().await.remove(&job_id);
                        error!(job_id = %job_id, error = %e, "failed starting job on compute node");
                        let _ = out_tx
                            .send(NodeToServer::JobExited {
                                job_id,
                                exit_code: None,
                                error: Some(e.to_string()),
                            })
                            .await;
                    }
                }
            });
        }
        ServerToNode::CancelJob { job_id } => {
            tokio::spawn(async move {
                let _ = runtime.runner.cancel(job_id).await;
                runtime.active_jobs.write().await.remove(&job_id);
            });
        }
        ServerToNode::CleanupJob {
            job_id,
            workspace_path,
            branch,
            is_worktree,
        } => {
            tokio::spawn(async move {
                let handle = runtime
                    .workspaces
                    .write()
                    .await
                    .remove(&job_id)
                    .unwrap_or(WorkspaceHandle {
                        job_id,
                        path: PathBuf::from(&workspace_path),
                        repo_root: None,
                        base_branch: None,
                        branch,
                        is_worktree,
                        note: None,
                    });
                let _ = runtime.runner.cleanup(&handle).await;
                let bundle_ws = runtime.data_dir.join("workspaces").join(job_id.to_string());
                if bundle_ws.exists() {
                    let _ = tokio::fs::remove_dir_all(&bundle_ws).await;
                }
            });
        }
        ServerToNode::SyncBundle {
            req_id,
            job_id,
            workspace_path,
            branch: _,
            upload_bundle_url,
            bundle_token,
        } => {
            tokio::spawn(async move {
                let ws_dir = runtime
                    .workspaces
                    .read()
                    .await
                    .get(&job_id)
                    .map(|h| h.path.clone())
                    .unwrap_or_else(|| PathBuf::from(&workspace_path));
                let upload_url = runtime.rewrite_url_for_node(&upload_bundle_url);
                let res = create_and_upload_bundle(&runtime, &ws_dir, &upload_url, &bundle_token).await;
                let frame = match res {
                    Ok(()) => NodeToServer::SyncBundleResult {
                        req_id,
                        ok: true,
                        error: None,
                    },
                    Err(e) => NodeToServer::SyncBundleResult {
                        req_id,
                        ok: false,
                        error: Some(e.to_string()),
                    },
                };
                let _ = out_tx.send(frame).await;
            });
        }
        ServerToNode::ExecCommand {
            req_id,
            job_id,
            cmd,
            stdin_b64,
        } => {
            tokio::spawn(async move {
                let stdin_bytes = stdin_b64
                    .as_deref()
                    .and_then(|b| BASE64.decode(b).ok());
                let res = handle_exec_command(&runtime, job_id, cmd, stdin_bytes).await;
                let frame = match res {
                    Ok((stdout, stderr, exit_code)) => NodeToServer::ExecResult {
                        req_id,
                        ok: true,
                        stdout_b64: BASE64.encode(stdout),
                        stderr_b64: BASE64.encode(stderr),
                        exit_code,
                        error: None,
                    },
                    Err(e) => NodeToServer::ExecResult {
                        req_id,
                        ok: false,
                        stdout_b64: String::new(),
                        stderr_b64: String::new(),
                        exit_code: -1,
                        error: Some(e.to_string()),
                    },
                };
                let _ = out_tx.send(frame).await;
            });
        }
        ServerToNode::RunEphemeralContainer {
            req_id,
            job_id,
            exec_id,
            image,
            command,
            workdir,
            mut env,
            timeout_secs,
            cpu_limit,
            memory_limit,
        } => {
            tokio::spawn(async move {
                runtime.normalize_control_plane_env(&mut env);
                let ws_path = runtime
                    .workspaces
                    .read()
                    .await
                    .get(&job_id)
                    .map(|h| h.path.clone())
                    .unwrap_or_else(|| runtime.data_dir.join("workspaces").join(job_id.to_string()));
                let spec = ContainerExecSpec {
                    job_id,
                    exec_id,
                    image,
                    command,
                    workdir,
                    workspace_path: ws_path,
                    env,
                    timeout_secs,
                    cpu_limit,
                    memory_limit,
                };
                let frame = match runtime.runner.run_ephemeral_container(spec).await {
                    Ok(res) => NodeToServer::ContainerExecResult {
                        req_id,
                        ok: true,
                        result: Some(res),
                        error: None,
                    },
                    Err(e) => NodeToServer::ContainerExecResult {
                        req_id,
                        ok: false,
                        result: None,
                        error: Some(e.to_string()),
                    },
                };
                let _ = out_tx.send(frame).await;
            });
        }
        ServerToNode::PtyOpen {
            session_id,
            job_id,
            cols,
            rows,
        } => {
            tokio::spawn(async move {
                if let Err(e) =
                    handle_pty_open(Arc::clone(&runtime), out_tx.clone(), session_id, job_id, cols, rows)
                        .await
                {
                    let _ = out_tx
                        .send(NodeToServer::PtyClosed {
                            session_id,
                            error: Some(e.to_string()),
                        })
                        .await;
                }
            });
        }
        ServerToNode::PtyInput {
            session_id,
            data_b64,
        } => {
            if let Ok(bytes) = BASE64.decode(data_b64) {
                let ptys = runtime.ptys.read().await;
                match ptys.get(&session_id) {
                    Some(NodePtyHandle::Local(sess)) => {
                        let _ = sess.write_input(&bytes);
                    }
                    Some(NodePtyHandle::Remote { input_tx, .. }) => {
                        let _ = input_tx.try_send(bytes);
                    }
                    None => {}
                }
            }
        }
        ServerToNode::PtyResize {
            session_id,
            cols,
            rows,
        } => {
            let ptys = runtime.ptys.read().await;
            match ptys.get(&session_id) {
                Some(NodePtyHandle::Local(sess)) => {
                    sess.resize(cols, rows);
                }
                Some(NodePtyHandle::Remote { resize_tx, .. }) => {
                    let _ = resize_tx.try_send((cols, rows));
                }
                None => {}
            }
        }
        ServerToNode::PtyClose { session_id } => {
            runtime.ptys.write().await.remove(&session_id);
        }
    }
}

async fn handle_provision_job(
    runtime: &NodeRuntime,
    job_id: Uuid,
    repo_url: Option<String>,
    repo_path: String,
    base_branch: Option<String>,
    bundle_download_url: Option<String>,
    bundle_token: Option<String>,
) -> Result<WorkspaceHandle> {
    if let (Some(bundle_url), Some(tok)) = (bundle_download_url, bundle_token) {
        let download_url = runtime.rewrite_url_for_node(&bundle_url);
        let bundles_dir = runtime.data_dir.join("bundles");
        let ws_root = runtime.data_dir.join("workspaces");
        tokio::fs::create_dir_all(&bundles_dir).await?;
        tokio::fs::create_dir_all(&ws_root).await?;

        let bundle_file = bundles_dir.join(format!("{job_id}.bundle"));
        let ws_dir = ws_root.join(job_id.to_string());
        if ws_dir.exists() {
            let _ = tokio::fs::remove_dir_all(&ws_dir).await;
        }

        let resp = runtime
            .http
            .get(&download_url)
            .bearer_auth(&tok)
            .send()
            .await
            .with_context(|| format!("failed downloading git bundle from {download_url}"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            bail!("control plane rejected git bundle download ({status}): {body}");
        }
        let bytes = resp.bytes().await?;
        tokio::fs::write(&bundle_file, &bytes).await?;

        let clone_out = Command::new("git")
            .args([
                "clone",
                &bundle_file.display().to_string(),
                &ws_dir.display().to_string(),
            ])
            .output()
            .await
            .context("failed spawning git clone for project bundle")?;
        let _ = tokio::fs::remove_file(&bundle_file).await;
        if !clone_out.status.success() {
            let stderr = String::from_utf8_lossy(&clone_out.stderr);
            bail!("git clone from control-plane bundle failed: {}", stderr.trim());
        }

        let short_id = &job_id.simple().to_string()[..8];
        let job_branch = format!("burl/{short_id}");

        let mut checkout_args = vec!["checkout", "-b", &job_branch];
        let base_ref = base_branch
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(b) = base_ref {
            // Only pass base ref if it resolves in the cloned bundle.
            let verify = Command::new("git")
                .args(["rev-parse", "--verify", b])
                .current_dir(&ws_dir)
                .output()
                .await;
            if verify.is_ok_and(|o| o.status.success()) {
                checkout_args.push(b);
            }
        }
        let co_out = Command::new("git")
            .args(&checkout_args)
            .current_dir(&ws_dir)
            .output()
            .await?;
        if !co_out.status.success() {
            let stderr = String::from_utf8_lossy(&co_out.stderr);
            debug!(job_id = %job_id, stderr = %stderr.trim(), "git checkout -b fallback to current HEAD");
        }

        return Ok(WorkspaceHandle {
            job_id,
            path: ws_dir,
            repo_root: None,
            base_branch,
            branch: Some(job_branch),
            is_worktree: false,
            note: Some("Synced project repository bundle from control plane.".to_string()),
        });
    }

    let target_repo = repo_url.unwrap_or(repo_path);
    let spec = RunSpec {
        job_id,
        repo_path: PathBuf::from(&target_repo),
        base_branch,
        owner_user_id: None,
        isolated_clone: true,
    };
    runtime
        .runner
        .provision(&spec)
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))
}

async fn create_and_upload_bundle(
    runtime: &NodeRuntime,
    ws_dir: &Path,
    upload_url: &str,
    bundle_token: &str,
) -> Result<()> {
    if !ws_dir.is_dir() || !ws_dir.join(".git").exists() {
        return Ok(());
    }

    let tmp_dir = runtime.data_dir.join("bundles");
    tokio::fs::create_dir_all(&tmp_dir).await?;
    let sync_id = Uuid::new_v4();
    let bundle_path = tmp_dir.join(format!("upload-{sync_id}.bundle"));
    let tmp_index = tmp_dir.join(format!("index-{sync_id}"));

    // Capture uncommitted working-tree changes into a synthetic ref `refs/burl/worktree-snapshot`
    // using a temporary GIT_INDEX_FILE so the node's own working tree and index are untouched.
    let status_out = Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(ws_dir)
        .output()
        .await?;
    let is_dirty = status_out.status.success() && !status_out.stdout.is_empty();
    let mut created_snapshot_ref = false;

    if is_dirty {
        let _ = Command::new("git")
            .args(["read-tree", "HEAD"])
            .env("GIT_INDEX_FILE", &tmp_index)
            .current_dir(ws_dir)
            .output()
            .await;
        let add_ok = Command::new("git")
            .args(["add", "-A"])
            .env("GIT_INDEX_FILE", &tmp_index)
            .current_dir(ws_dir)
            .output()
            .await
            .is_ok_and(|o| o.status.success());
        if add_ok {
            if let Ok(tree_out) = Command::new("git")
                .args(["write-tree"])
                .env("GIT_INDEX_FILE", &tmp_index)
                .current_dir(ws_dir)
                .output()
                .await
            {
                if tree_out.status.success() {
                    let tree_sha = String::from_utf8_lossy(&tree_out.stdout).trim().to_string();
                    if !tree_sha.is_empty() {
                        let head_sha = Command::new("git")
                            .args(["rev-parse", "HEAD"])
                            .current_dir(ws_dir)
                            .output()
                            .await
                            .ok()
                            .filter(|o| o.status.success())
                            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                            .filter(|s| !s.is_empty());

                        let mut commit_cmd = Command::new("git");
                        commit_cmd.args(["commit-tree", &tree_sha]);
                        if let Some(parent) = head_sha {
                            commit_cmd.args(["-p", &parent]);
                        }
                        commit_cmd
                            .args(["-m", "burl-node-worktree-snapshot"])
                            .env("GIT_AUTHOR_NAME", "Burl Node")
                            .env("GIT_AUTHOR_EMAIL", "burl-node@local")
                            .env("GIT_COMMITTER_NAME", "Burl Node")
                            .env("GIT_COMMITTER_EMAIL", "burl-node@local")
                            .current_dir(ws_dir);
                        if let Ok(commit_out) = commit_cmd.output().await {
                            if commit_out.status.success() {
                                let commit_sha = String::from_utf8_lossy(&commit_out.stdout)
                                    .trim()
                                    .to_string();
                                if !commit_sha.is_empty() {
                                    let _ = Command::new("git")
                                        .args(["update-ref", "refs/burl/worktree-snapshot", &commit_sha])
                                        .current_dir(ws_dir)
                                        .output()
                                        .await;
                                    created_snapshot_ref = true;
                                }
                            }
                        }
                    }
                }
            }
        }
        let _ = tokio::fs::remove_file(&tmp_index).await;
    }

    let mut bundle_args = vec![
        "bundle".to_string(),
        "create".to_string(),
        bundle_path.display().to_string(),
        "HEAD".to_string(),
        "--branches".to_string(),
    ];
    if created_snapshot_ref {
        bundle_args.push("refs/burl/worktree-snapshot".to_string());
    }

    let bundle_out = Command::new("git")
        .args(&bundle_args)
        .current_dir(ws_dir)
        .output()
        .await?;

    if created_snapshot_ref {
        let _ = Command::new("git")
            .args(["update-ref", "-d", "refs/burl/worktree-snapshot"])
            .current_dir(ws_dir)
            .output()
            .await;
    }

    if !bundle_out.status.success() {
        let stderr = String::from_utf8_lossy(&bundle_out.stderr);
        let _ = tokio::fs::remove_file(&bundle_path).await;
        bail!("git bundle create failed: {}", stderr.trim());
    }

    let bytes = tokio::fs::read(&bundle_path).await?;
    let _ = tokio::fs::remove_file(&bundle_path).await;

    let resp = runtime
        .http
        .post(upload_url)
        .bearer_auth(bundle_token)
        .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
        .body(bytes)
        .send()
        .await
        .with_context(|| format!("failed uploading git bundle to {upload_url}"))?;

    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        bail!("control plane rejected git bundle upload ({status}): {body}");
    }
    Ok(())
}

async fn handle_exec_command(
    runtime: &NodeRuntime,
    job_id: Uuid,
    cmd: Vec<String>,
    stdin_bytes: Option<Vec<u8>>,
) -> Result<(Vec<u8>, Vec<u8>, i32)> {
    if cmd.is_empty() {
        bail!("exec command cannot be empty");
    }

    // First try container-native exec when running in Docker/Podman and container is alive.
    if let Ok(Some(out)) = runtime
        .runner
        .exec_command(job_id, cmd.clone(), stdin_bytes.clone())
        .await
    {
        return Ok((out.stdout, out.stderr, out.exit_code));
    }

    let ws_dir = runtime
        .workspaces
        .read()
        .await
        .get(&job_id)
        .map(|h| h.path.clone())
        .ok_or_else(|| anyhow::anyhow!("workspace for job {job_id} is not present on this node"))?;

    let mut command = Command::new(&cmd[0]);
    command.args(&cmd[1..]);
    command.current_dir(&ws_dir);
    command.stdout(Stdio::piped());
    command.stderr(Stdio::piped());
    if stdin_bytes.is_some() {
        command.stdin(Stdio::piped());
    } else {
        command.stdin(Stdio::null());
    }
    for secret in CONTROL_PLANE_SECRET_ENVS {
        command.env_remove(secret);
    }

    let mut child = command
        .spawn()
        .with_context(|| format!("failed spawning '{}' on compute node", cmd[0]))?;
    if let Some(input) = stdin_bytes {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(&input).await;
            let _ = stdin.shutdown().await;
        }
    }
    let output = child.wait_with_output().await?;
    Ok((
        output.stdout,
        output.stderr,
        output.status.code().unwrap_or(-1),
    ))
}

async fn handle_pty_open(
    runtime: Arc<NodeRuntime>,
    out_tx: mpsc::Sender<NodeToServer>,
    session_id: Uuid,
    job_id: Uuid,
    cols: u16,
    rows: u16,
) -> Result<()> {
    if let Ok(Some(RemoteTerminal {
        mut output_rx,
        input_tx,
        resize_tx,
    })) = runtime.runner.open_terminal(job_id, cols, rows).await
    {
        runtime
            .ptys
            .write()
            .await
            .insert(session_id, NodePtyHandle::Remote { input_tx, resize_tx });
        let rt = Arc::clone(&runtime);
        tokio::spawn(async move {
            while let Some(bytes) = output_rx.recv().await {
                if out_tx
                    .send(NodeToServer::PtyData {
                        session_id,
                        data_b64: BASE64.encode(&bytes),
                    })
                    .await
                    .is_err()
                {
                    break;
                }
            }
            rt.ptys.write().await.remove(&session_id);
            let _ = out_tx
                .send(NodeToServer::PtyClosed {
                    session_id,
                    error: None,
                })
                .await;
        });
        return Ok(());
    }

    let handle = runtime
        .workspaces
        .read()
        .await
        .get(&job_id)
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("workspace for job {job_id} is not present on this node"))?;
    let ws_dir = handle.path.clone();

    let session = if let Some(ref lr) = runtime.local_runner {
        let shell = std::env::var("SHELL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "/bin/sh".to_string());
        let shell_launch = LaunchSpec {
            program: shell,
            args: Vec::new(),
            env: HashMap::new(),
            cwd: ws_dir.clone(),
        };
        if let Some((bwrap_bin, bwrap_args)) = lr
            .wrap_command_for_job(&handle, &shell_launch, true)
            .map_err(|e| anyhow::anyhow!("{e}"))?
        {
            runtime
                .pty
                .get_or_spawn_command(session_id, &bwrap_bin, &bwrap_args, None, cols, rows)
                .await
                .map_err(|e| anyhow::anyhow!("{e}"))?
        } else {
            runtime
                .pty
                .get_or_spawn(session_id, ws_dir, cols, rows)
                .await
                .map_err(|e| anyhow::anyhow!("{e}"))?
        }
    } else {
        runtime
            .pty
            .get_or_spawn(session_id, ws_dir, cols, rows)
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?
    };
    let (snapshot, mut rx) = session.attach();
    runtime
        .ptys
        .write()
        .await
        .insert(session_id, NodePtyHandle::Local(Arc::clone(&session)));

    if !snapshot.is_empty() {
        let _ = out_tx
            .send(NodeToServer::PtyData {
                session_id,
                data_b64: BASE64.encode(&snapshot),
            })
            .await;
    }

    let rt = Arc::clone(&runtime);
    tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(bytes) => {
                    if out_tx
                        .send(NodeToServer::PtyData {
                            session_id,
                            data_b64: BASE64.encode(&bytes),
                        })
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
        rt.ptys.write().await.remove(&session_id);
        let _ = out_tx
            .send(NodeToServer::PtyClosed {
                session_id,
                error: None,
            })
            .await;
    });

    Ok(())
}

fn normalize_arch_tag(raw: &str) -> &str {
    match raw {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        other => other,
    }
}

fn detect_hostname() -> String {
    if let Ok(h) = std::env::var("HOSTNAME") {
        let trimmed = h.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    if let Ok(h) = std::fs::read_to_string("/etc/hostname") {
        let trimmed = h.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    "burl-node".to_string()
}

fn detect_container_cli_name() -> Option<String> {
    for bin in ["docker", "podman"] {
        if std::process::Command::new(bin)
            .arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
        {
            return Some(bin.to_string());
        }
    }
    None
}
