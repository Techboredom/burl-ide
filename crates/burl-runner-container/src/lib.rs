use async_trait::async_trait;
use burl_core::{
    BurlError, ExecOutput, JobRunner, LaunchSpec, OutputChunk, OutputStream, PreviewEndpoint,
    RecoveredJob, RecoveredJobState, RemoteTerminal, Result, RunSpec, RunningProcess,
    WorkspaceHandle, CONTROL_PLANE_SECRET_ENVS,
};
use burl_runner_local::LocalWorktreeRunner;
use portable_pty::{native_pty_system, CommandBuilder, PtySize};
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot};
use tracing::{debug, info, warn};
use uuid::Uuid;

const MANAGED_BY_LABEL: &str = "burl.managed-by";
const JOB_ID_LABEL: &str = "burl.job_id";
const ENGINE_LABEL: &str = "burl.engine";

/// Internal control-plane env vars consumed by the runner rather than forwarded into containers.
const RUNNER_INTERNAL_ENVS: &[&str] = &[
    "BURL_CONTAINER_IMAGE",
    "BURL_K8S_STEP_IMAGE",
    "BURL_K8S_STEP_CPU_LIMIT",
    "BURL_K8S_STEP_MEMORY_LIMIT",
    "BURL_K8S_ARTIFACTS_MOUNT",
];

const MAX_EXEC_OUTPUT_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContainerEngine {
    Docker,
    Podman,
}

impl ContainerEngine {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Docker => "docker",
            Self::Podman => "podman",
        }
    }

    pub fn default_cli(&self) -> &'static str {
        self.as_str()
    }

    pub fn host_gateway_hostname(&self) -> &'static str {
        match self {
            Self::Docker => "host.docker.internal",
            Self::Podman => "host.containers.internal",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ContainerRunnerConfig {
    pub engine: ContainerEngine,
    /// Optional explicit binary override (e.g. `nerdctl` or `/opt/podman/bin/podman`).
    pub cli_binary: Option<String>,
    /// Default OCI container image used for agent jobs when not overridden per-plugin/per-step.
    pub image: String,
    /// Host directory where isolated per-job git worktrees are created before bind-mounting.
    pub worktree_root: PathBuf,
    /// Optional container network mode (e.g. `none`, `bridge`, `slirp4netns`, or custom network).
    pub network: Option<String>,
    /// Optional container memory limit passed to `--memory` (e.g. `4g`).
    pub memory_limit: Option<String>,
    /// Optional container CPU limit passed to `--cpus` (e.g. `2`).
    pub cpu_limit: Option<String>,
    /// Maximum PIDs inside the container (`--pids-limit`); defaults to `512`.
    pub pids_limit: Option<u32>,
    /// Optional SELinux bind-mount relabel suffix (`"Z"` for private or `"z"` for shared).
    pub selinux_relabel: Option<String>,
    /// Automatically pass `--userns=keep-id` for Podman so rootless containers keep host UID/GID.
    pub podman_userns_keep_id: bool,
    /// Automatically pass `--add-host=host.docker.internal:host-gateway` for Docker when networked.
    pub add_host_gateway: bool,
    /// Optional host artifacts directory bind-mounted to `/artifacts` when present.
    pub artifacts_dir: Option<PathBuf>,
}

pub struct ContainerRunner {
    config: ContainerRunnerConfig,
    local_worktrees: Arc<LocalWorktreeRunner>,
}

impl ContainerRunner {
    pub fn new(config: ContainerRunnerConfig) -> Result<Self> {
        validate_config(&config)?;
        let local_worktrees = Arc::new(LocalWorktreeRunner::new(config.worktree_root.clone())?);
        Ok(Self {
            config,
            local_worktrees,
        })
    }

    pub fn cli_bin(&self) -> &str {
        self.config
            .cli_binary
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| self.config.engine.default_cli())
    }

    pub fn engine(&self) -> ContainerEngine {
        self.config.engine
    }

    pub fn local_worktrees(&self) -> Arc<LocalWorktreeRunner> {
        Arc::clone(&self.local_worktrees)
    }

    /// Verifies that the configured Docker/Podman CLI binary is installed and reachable.
    pub async fn verify_cli(&self) -> Result<String> {
        let bin = self.cli_bin();
        let out = Command::new(bin)
            .args(["version", "--format", "{{.Client.Version}}"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .await
            .map_err(|e| {
                BurlError::Runner(format!(
                    "failed to invoke container CLI '{bin}': {e} (is {} installed and on PATH?)",
                    self.config.engine.as_str()
                ))
            })?;
        if !out.status.success() {
            // Fallback to plain `--version` for CLIs with different Go template shapes
            let fallback = Command::new(bin)
                .arg("--version")
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .output()
                .await
                .map_err(|e| BurlError::Runner(format!("container CLI '{bin}' failed: {e}")))?;
            if !fallback.status.success() {
                return Err(BurlError::Runner(format!(
                    "container CLI '{bin}' returned non-zero status: {}",
                    String::from_utf8_lossy(&fallback.stderr).trim()
                )));
            }
            return Ok(String::from_utf8_lossy(&fallback.stdout).trim().to_string());
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    /// Removes orphaned containers managed by Burl whose `burl.job_id` is not in `known_job_ids`.
    pub async fn gc_orphaned_containers(&self, known_job_ids: &HashSet<Uuid>) -> usize {
        let bin = self.cli_bin();
        let Ok(out) = Command::new(bin)
            .args([
                "ps",
                "-a",
                "--filter",
                &format!("label={MANAGED_BY_LABEL}=burl"),
                "--format",
                "{{.Names}}\t{{.Label \"burl.job_id\"}}\t{{.State}}",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
            .await
        else {
            return 0;
        };
        if !out.status.success() {
            return 0;
        }
        let mut removed = 0usize;
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let mut cols = line.split('\t');
            let (Some(name), Some(id_str), Some(state)) = (cols.next(), cols.next(), cols.next())
            else {
                continue;
            };
            let Ok(job_id) = Uuid::parse_str(id_str.trim()) else {
                continue;
            };
            if !known_job_ids.contains(&job_id) && !state.trim().eq_ignore_ascii_case("running") {
                let _ = Command::new(bin)
                    .args(["rm", "-f", name.trim()])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .await;
                removed += 1;
            }
        }
        removed
    }

    async fn is_container_running(&self, container_name: &str) -> bool {
        let Ok(out) = Command::new(self.cli_bin())
            .args(["inspect", "-f", "{{.State.Running}}", container_name])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
            .await
        else {
            return false;
        };
        out.status.success()
            && String::from_utf8_lossy(&out.stdout)
                .trim()
                .eq_ignore_ascii_case("true")
    }

    fn spawn_log_and_wait_monitors(
        cli_bin: String,
        container_name: String,
    ) -> Result<RunningProcess> {
        let (output_tx, output_rx) = mpsc::channel::<OutputChunk>(512);
        let (exit_tx, exit_rx) = oneshot::channel::<Result<Option<i32>>>();

        // Stream live container stdout/stderr via `<cli> logs -f <container>`
        let mut logs_cmd = Command::new(&cli_bin);
        logs_cmd
            .args(["logs", "-f", &container_name])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut logs_child = logs_cmd.spawn().map_err(|e| {
            BurlError::Runner(format!(
                "failed to attach logs stream via '{cli_bin} logs -f {container_name}': {e}"
            ))
        })?;

        let stdout = logs_child.stdout.take();
        let stderr = logs_child.stderr.take();
        let stdout_task =
            stdout.map(|out| spawn_line_reader(out, OutputStream::Stdout, output_tx.clone()));
        let stderr_task =
            stderr.map(|err| spawn_line_reader(err, OutputStream::Stderr, output_tx.clone()));
        drop(output_tx);

        // Wait for container exit code via `<cli> wait <container>`
        let wait_cli = cli_bin.clone();
        let wait_name = container_name.clone();
        tokio::spawn(async move {
            let wait_res = Command::new(&wait_cli)
                .args(["wait", &wait_name])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .output()
                .await;

            // Ensure log stream finishes draining
            let _ = logs_child.wait().await;
            if let Some(t) = stdout_task {
                let _ = t.await;
            }
            if let Some(t) = stderr_task {
                let _ = t.await;
            }

            let exit = match wait_res {
                Ok(out) if out.status.success() => {
                    let parsed = String::from_utf8_lossy(&out.stdout)
                        .lines()
                        .last()
                        .and_then(|s| s.trim().parse::<i32>().ok());
                    Ok(parsed.or(Some(0)))
                }
                Ok(out) => {
                    let stderr_msg = String::from_utf8_lossy(&out.stderr).trim().to_string();
                    Err(BurlError::Runner(format!(
                        "container wait failed for '{wait_name}': {stderr_msg}"
                    )))
                }
                Err(e) => Err(BurlError::Io(e)),
            };
            let _ = exit_tx.send(exit);
        });

        Ok(RunningProcess { output_rx, exit_rx })
    }
}

pub fn container_name_for_job(job_id: Uuid) -> String {
    let short = &job_id.simple().to_string()[..12];
    format!("burl-job-{short}")
}

fn validate_config(cfg: &ContainerRunnerConfig) -> Result<()> {
    if cfg.image.trim().is_empty() || cfg.image.trim().starts_with('-') {
        return Err(BurlError::InvalidRequest(format!(
            "invalid container image '{}'",
            cfg.image
        )));
    }
    if let Some(ref relabel) = cfg.selinux_relabel {
        if relabel != "Z" && relabel != "z" {
            return Err(BurlError::InvalidRequest(format!(
                "invalid SELinux relabel option '{relabel}' (expected 'Z' or 'z')"
            )));
        }
    }
    if let Some(ref net) = cfg.network {
        if net.trim().is_empty() || net.trim().starts_with('-') {
            return Err(BurlError::InvalidRequest(format!(
                "invalid container network '{net}'"
            )));
        }
    }
    Ok(())
}

/// Rewrites loopback `BURL_CONTROL_PLANE_URL` values (`127.0.0.1`, `localhost`, `[::1]`) to
/// the container engine's host-gateway alias (`host.docker.internal` or `host.containers.internal`)
/// so containerized `burl worker` processes can connect back to a host-local control plane.
pub fn rewrite_control_plane_url_for_container(url: &str, engine: ContainerEngine) -> String {
    let gateway = engine.host_gateway_hostname();
    for scheme in ["http://", "https://", "ws://", "wss://"] {
        if let Some(rest) = url.strip_prefix(scheme) {
            for loopback in ["127.0.0.1", "localhost", "[::1]"] {
                if let Some(after) = rest.strip_prefix(loopback) {
                    if after.is_empty()
                        || after.starts_with(':')
                        || after.starts_with('/')
                        || after.starts_with('?')
                    {
                        return format!("{scheme}{gateway}{after}");
                    }
                }
            }
        }
    }
    url.to_string()
}

fn format_bind_mount(host: &Path, container: &str, selinux_relabel: Option<&str>) -> String {
    match selinux_relabel {
        Some(opt) if opt == "Z" || opt == "z" => {
            format!("{}:{container}:{opt}", host.display())
        }
        _ => format!("{}:{container}", host.display()),
    }
}

/// Pure, deterministic builder for `<docker|podman> run -d ...` arguments and safe child env map.
/// Secret values are passed via `-e KEY` referencing the child process environment so they never
/// appear in host command-line arguments (`ps aux` / `/proc/<pid>/cmdline`).
pub fn build_container_run_invocation(
    config: &ContainerRunnerConfig,
    handle: &WorkspaceHandle,
    launch: &LaunchSpec,
) -> Result<(Vec<String>, HashMap<String, String>)> {
    let container_name = container_name_for_job(handle.job_id);
    let image = launch
        .env
        .get("BURL_CONTAINER_IMAGE")
        .or_else(|| launch.env.get("BURL_K8S_STEP_IMAGE"))
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| config.image.trim());

    if image.starts_with('-') || image.is_empty() {
        return Err(BurlError::InvalidRequest(format!(
            "invalid container image override '{image}'"
        )));
    }

    let memory = launch
        .env
        .get("BURL_K8S_STEP_MEMORY_LIMIT")
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| config.memory_limit.as_deref().map(str::trim).filter(|s| !s.is_empty()));

    let cpus = launch
        .env
        .get("BURL_K8S_STEP_CPU_LIMIT")
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| config.cpu_limit.as_deref().map(str::trim).filter(|s| !s.is_empty()));

    let mut args = vec![
        "run".to_string(),
        "-d".to_string(),
        "--init".to_string(),
        "--name".to_string(),
        container_name,
        "--label".to_string(),
        format!("{MANAGED_BY_LABEL}=burl"),
        "--label".to_string(),
        format!("{JOB_ID_LABEL}={}", handle.job_id),
        "--label".to_string(),
        format!("{ENGINE_LABEL}={}", config.engine.as_str()),
        // Hardened OCI defaults
        "--cap-drop=ALL".to_string(),
        "--security-opt=no-new-privileges".to_string(),
    ];

    if let Some(pids) = config.pids_limit {
        if pids > 0 {
            args.push("--pids-limit".to_string());
            args.push(pids.to_string());
        }
    }

    if let Some(mem) = memory {
        args.push("--memory".to_string());
        args.push(mem.to_string());
    }

    if let Some(cpu) = cpus {
        args.push("--cpus".to_string());
        args.push(cpu.to_string());
    }

    let is_network_none = config
        .network
        .as_deref()
        .is_some_and(|n| n.trim().eq_ignore_ascii_case("none"));
    if let Some(ref net) = config.network {
        let trimmed = net.trim();
        if !trimmed.is_empty() {
            args.push("--network".to_string());
            args.push(trimmed.to_string());
        }
    }

    // Engine-specific ergonomics
    match config.engine {
        ContainerEngine::Podman => {
            if config.podman_userns_keep_id {
                args.push("--userns=keep-id".to_string());
            }
        }
        ContainerEngine::Docker => {
            if config.add_host_gateway && !is_network_none {
                args.push("--add-host=host.docker.internal:host-gateway".to_string());
            }
        }
    }

    let relabel = config.selinux_relabel.as_deref();
    // Mount isolated job workspace at `/workspace`
    args.push("-v".to_string());
    args.push(format_bind_mount(&handle.path, "/workspace", relabel));

    // If this workspace is a git worktree, mount the parent repo's `.git` common directory at
    // its identical path so `git status`/`commit`/`diff` inside the container resolve gitdir.
    if handle.is_worktree {
        if let Some(ref repo_root) = handle.repo_root {
            let dot_git = repo_root.join(".git");
            if dot_git.is_dir() {
                let git_str = dot_git.display().to_string();
                args.push("-v".to_string());
                args.push(format_bind_mount(&dot_git, &git_str, relabel));
            }
        }
    }

    // Optional pipeline artifacts directory bind-mount
    if let Some(ref artifacts_dir) = config.artifacts_dir {
        args.push("-v".to_string());
        args.push(format_bind_mount(artifacts_dir, "/artifacts", relabel));
    }

    args.push("-w".to_string());
    args.push("/workspace".to_string());

    // Collect sanitized environment variables; pass keys via `-e KEY` and values via child env
    let mut child_env: HashMap<String, String> = HashMap::new();
    let mut sorted_keys: Vec<&String> = launch.env.keys().collect();
    sorted_keys.sort();
    for key in sorted_keys {
        if CONTROL_PLANE_SECRET_ENVS.contains(&key.as_str())
            || RUNNER_INTERNAL_ENVS.contains(&key.as_str())
        {
            continue;
        }
        let raw_val = &launch.env[key];
        let val = if key == "BURL_WORKSPACE_DIR" {
            "/workspace".to_string()
        } else if key == "BURL_CONTROL_PLANE_URL" {
            rewrite_control_plane_url_for_container(raw_val, config.engine)
        } else {
            raw_val.clone()
        };
        args.push("-e".to_string());
        args.push(key.clone());
        child_env.insert(key.clone(), val);
    }

    args.push(image.to_string());
    args.push(launch.program.clone());
    args.extend(launch.args.iter().cloned());

    Ok((args, child_env))
}

fn parse_reconcile_output(stdout: &str) -> Vec<RecoveredJob> {
    let mut recovered = Vec::new();
    for line in stdout.lines() {
        let mut cols = line.split('\t');
        let (Some(id_str), Some(state_str), status_str) =
            (cols.next(), cols.next(), cols.next().unwrap_or(""))
        else {
            continue;
        };
        let Ok(job_id) = Uuid::parse_str(id_str.trim()) else {
            continue;
        };
        let state = classify_container_state(state_str.trim(), status_str.trim());
        recovered.push(RecoveredJob { job_id, state });
    }
    recovered
}

fn classify_container_state(state: &str, status: &str) -> RecoveredJobState {
    let lower = state.to_ascii_lowercase();
    if lower == "running" || lower == "restarting" || lower == "created" || lower == "paused" {
        return RecoveredJobState::Running;
    }
    if let Some(code) = parse_exit_code_from_status(status) {
        if code == 0 {
            return RecoveredJobState::Succeeded {
                exit_code: Some(0),
            };
        }
        return RecoveredJobState::Failed {
            exit_code: Some(code),
            message: Some(format!("container exited with code {code}")),
        };
    }
    RecoveredJobState::Failed {
        exit_code: None,
        message: Some(format!("container in state '{state}' ({status})")),
    }
}

fn parse_exit_code_from_status(status: &str) -> Option<i32> {
    // Handles Docker/Podman formats like "Exited (0) 2 minutes ago" or "Exited (137) 5 seconds ago"
    let start = status.find("Exited (")? + "Exited (".len();
    let rest = &status[start..];
    let end = rest.find(')')?;
    rest[..end].trim().parse::<i32>().ok()
}

fn parse_container_ip(inspect_stdout: &str) -> Option<IpAddr> {
    for token in inspect_stdout.split_whitespace() {
        if let Ok(ip) = token.trim().parse::<IpAddr>() {
            if !ip.is_unspecified() && !ip.is_loopback() {
                return Some(ip);
            }
        }
    }
    None
}

fn spawn_line_reader<R: tokio::io::AsyncRead + Unpin + Send + 'static>(
    reader: R,
    stream: OutputStream,
    tx: mpsc::Sender<OutputChunk>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut lines = BufReader::new(reader).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if tx.send(OutputChunk { stream, line }).await.is_err() {
                break;
            }
        }
    })
}

async fn read_bounded<R: tokio::io::AsyncRead + Unpin>(mut reader: R, limit: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    while out.len() < limit {
        match reader.read(&mut buf).await {
            Ok(0) => break,
            Ok(n) => {
                let take = n.min(limit - out.len());
                out.extend_from_slice(&buf[..take]);
            }
            Err(_) => break,
        }
    }
    out
}

#[async_trait]
impl JobRunner for ContainerRunner {
    async fn provision(&self, spec: &RunSpec) -> Result<WorkspaceHandle> {
        let mut handle = self.local_worktrees.provision(spec).await?;
        let engine_label = self.config.engine.as_str();
        let note = match handle.note.take() {
            Some(existing) => format!("{existing}; isolated in {engine_label} container"),
            None => format!("Isolated in {engine_label} container"),
        };
        handle.note = Some(note);
        Ok(handle)
    }

    async fn start(&self, handle: &WorkspaceHandle, launch: LaunchSpec) -> Result<RunningProcess> {
        let bin = self.cli_bin().to_string();
        let container_name = container_name_for_job(handle.job_id);

        // Clean up any prior exited container with the same deterministic name (e.g. on resume/rewind)
        let _ = Command::new(&bin)
            .args(["rm", "-f", &container_name])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;

        let (args, child_env) = build_container_run_invocation(&self.config, handle, &launch)?;
        debug!(
            job_id = %handle.job_id,
            engine = self.config.engine.as_str(),
            container = %container_name,
            "starting isolated agent container"
        );

        let mut cmd = Command::new(&bin);
        for secret in CONTROL_PLANE_SECRET_ENVS {
            cmd.env_remove(secret);
        }
        cmd.args(&args)
            .envs(&child_env)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let out = cmd.output().await.map_err(|e| {
            BurlError::Runner(format!(
                "failed to launch {} container via '{bin}': {e}",
                self.config.engine.as_str()
            ))
        })?;

        if !out.status.success() {
            let err_msg = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(BurlError::Runner(format!(
                "{} run failed for '{container_name}': {err_msg}",
                self.config.engine.as_str()
            )));
        }

        info!(
            job_id = %handle.job_id,
            engine = self.config.engine.as_str(),
            container = %container_name,
            "started container"
        );

        Self::spawn_log_and_wait_monitors(bin, container_name)
    }

    async fn attach_running(&self, job_id: Uuid) -> Result<Option<RunningProcess>> {
        let container_name = container_name_for_job(job_id);
        if !self.is_container_running(&container_name).await {
            return Ok(None);
        }
        let proc = Self::spawn_log_and_wait_monitors(self.cli_bin().to_string(), container_name)?;
        Ok(Some(proc))
    }

    async fn cancel(&self, job_id: Uuid) -> Result<()> {
        let bin = self.cli_bin();
        let container_name = container_name_for_job(job_id);
        let _ = Command::new(bin)
            .args(["stop", "-t", "5", &container_name])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
        let _ = Command::new(bin)
            .args(["rm", "-f", &container_name])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
        Ok(())
    }

    async fn reconcile(&self) -> Result<Vec<RecoveredJob>> {
        let bin = self.cli_bin();
        let out = Command::new(bin)
            .args([
                "ps",
                "-a",
                "--filter",
                &format!("label={MANAGED_BY_LABEL}=burl"),
                "--format",
                "{{.Label \"burl.job_id\"}}\t{{.State}}\t{{.Status}}",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .await;

        match out {
            Ok(o) if o.status.success() => Ok(parse_reconcile_output(&String::from_utf8_lossy(
                &o.stdout,
            ))),
            Ok(o) => {
                warn!(
                    engine = self.config.engine.as_str(),
                    stderr = %String::from_utf8_lossy(&o.stderr).trim(),
                    "container reconcile listing failed"
                );
                Ok(Vec::new())
            }
            Err(e) => {
                warn!(
                    engine = self.config.engine.as_str(),
                    error = %e,
                    "container reconcile command failed"
                );
                Ok(Vec::new())
            }
        }
    }

    async fn cleanup(&self, handle: &WorkspaceHandle) -> Result<()> {
        let bin = self.cli_bin();
        let container_name = container_name_for_job(handle.job_id);
        let _ = Command::new(bin)
            .args(["rm", "-f", &container_name])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
        self.local_worktrees.cleanup(handle).await
    }

    async fn open_terminal(
        &self,
        job_id: Uuid,
        cols: u16,
        rows: u16,
    ) -> Result<Option<RemoteTerminal>> {
        let container_name = container_name_for_job(job_id);
        if !self.is_container_running(&container_name).await {
            // Fall back cleanly to host worktree PTY when container is no longer running.
            return Ok(None);
        }

        let bin = self.cli_bin().to_string();
        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(PtySize {
                rows: rows.max(4),
                cols: cols.max(20),
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| BurlError::Runner(format!("failed to open container exec PTY: {e}")))?;

        let mut cmd = CommandBuilder::new(&bin);
        for secret in CONTROL_PLANE_SECRET_ENVS {
            cmd.env_remove(secret);
        }
        cmd.args([
            "exec",
            "-it",
            "-e",
            "TERM=xterm-256color",
            "-e",
            "COLORTERM=truecolor",
            "-w",
            "/workspace",
            &container_name,
            "/bin/sh",
            "-lc",
            "exec ${SHELL:-/bin/sh}",
        ]);

        let mut child = pair.slave.spawn_command(cmd).map_err(|e| {
            BurlError::Runner(format!(
                "failed to spawn '{bin} exec -it {container_name}': {e}"
            ))
        })?;
        drop(pair.slave);

        let mut reader = pair
            .master
            .try_clone_reader()
            .map_err(|e| BurlError::Runner(format!("failed to clone container PTY reader: {e}")))?;
        let mut writer = pair
            .master
            .take_writer()
            .map_err(|e| BurlError::Runner(format!("failed to take container PTY writer: {e}")))?;
        let master = pair.master;

        let (output_tx, output_rx) = mpsc::channel::<Vec<u8>>(256);
        let (input_tx, mut input_rx) = mpsc::channel::<Vec<u8>>(256);
        let (resize_tx, mut resize_rx) = mpsc::channel::<(u16, u16)>(32);

        // Blocking reader thread -> async output channel
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if output_tx.blocking_send(buf[..n].to_vec()).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            let _ = child.kill();
            let _ = child.wait();
        });

        // Writer + resize task
        tokio::spawn(async move {
            let master = master;
            loop {
                tokio::select! {
                    data = input_rx.recv() => {
                        match data {
                            Some(bytes) => {
                                if writer.write_all(&bytes).is_err() || writer.flush().is_err() {
                                    break;
                                }
                            }
                            None => break,
                        }
                    }
                    sz = resize_rx.recv() => {
                        match sz {
                            Some((c, r)) => {
                                let _ = master.resize(PtySize {
                                    rows: r.max(4),
                                    cols: c.max(20),
                                    pixel_width: 0,
                                    pixel_height: 0,
                                });
                            }
                            None => break,
                        }
                    }
                }
            }
        });

        Ok(Some(RemoteTerminal {
            output_rx,
            input_tx,
            resize_tx,
        }))
    }

    async fn exec_command(
        &self,
        job_id: Uuid,
        cmd_args: Vec<String>,
        stdin_bytes: Option<Vec<u8>>,
    ) -> Result<Option<ExecOutput>> {
        if cmd_args.is_empty() {
            return Err(BurlError::InvalidRequest("empty exec command".to_string()));
        }
        let container_name = container_name_for_job(job_id);
        if !self.is_container_running(&container_name).await {
            return Ok(None);
        }

        let bin = self.cli_bin();
        let mut cmd = Command::new(bin);
        for secret in CONTROL_PLANE_SECRET_ENVS {
            cmd.env_remove(secret);
        }
        cmd.arg("exec");
        if stdin_bytes.is_some() {
            cmd.arg("-i");
        }
        cmd.args(["-w", "/workspace", &container_name])
            .args(&cmd_args)
            .stdin(if stdin_bytes.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = cmd
            .spawn()
            .map_err(|e| BurlError::Runner(format!("failed to spawn '{bin} exec': {e}")))?;

        if let (Some(bytes), Some(mut stdin_pipe)) = (stdin_bytes, child.stdin.take()) {
            let _ = stdin_pipe.write_all(&bytes).await;
            let _ = stdin_pipe.shutdown().await;
        }

        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();
        let (stdout, stderr, status) = tokio::join!(
            async {
                match stdout_pipe {
                    Some(r) => read_bounded(r, MAX_EXEC_OUTPUT_BYTES).await,
                    None => Vec::new(),
                }
            },
            async {
                match stderr_pipe {
                    Some(r) => read_bounded(r, MAX_EXEC_OUTPUT_BYTES).await,
                    None => Vec::new(),
                }
            },
            child.wait(),
        );

        let exit_code = status.ok().and_then(|s| s.code()).unwrap_or(1);
        Ok(Some(ExecOutput {
            stdout,
            stderr,
            exit_code,
        }))
    }

    async fn preview_endpoint(&self, job_id: Uuid) -> Result<PreviewEndpoint> {
        let container_name = container_name_for_job(job_id);
        if !self.is_container_running(&container_name).await {
            return Ok(PreviewEndpoint::Loopback);
        }
        let Ok(out) = Command::new(self.cli_bin())
            .args([
                "inspect",
                "-f",
                "{{range .NetworkSettings.Networks}}{{.IPAddress}} {{end}}",
                &container_name,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
            .await
        else {
            return Ok(PreviewEndpoint::Loopback);
        };
        if out.status.success() {
            if let Some(ip) = parse_container_ip(&String::from_utf8_lossy(&out.stdout)) {
                return Ok(PreviewEndpoint::PodIp(ip));
            }
        }
        Ok(PreviewEndpoint::Loopback)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    fn sample_handle(job_id: Uuid) -> WorkspaceHandle {
        WorkspaceHandle {
            job_id,
            path: PathBuf::from("/tmp/burl-worktrees/job-1"),
            repo_root: None,
            base_branch: Some("main".to_string()),
            branch: Some("burl/job-1".to_string()),
            is_worktree: false,
            note: None,
        }
    }

    fn sample_launch() -> LaunchSpec {
        let mut env = HashMap::new();
        env.insert(
            "BURL_CONTROL_PLANE_URL".to_string(),
            "http://127.0.0.1:3080".to_string(),
        );
        env.insert(
            "BURL_WORKSPACE_DIR".to_string(),
            "/tmp/burl-worktrees/job-1".to_string(),
        );
        env.insert("BURL_TOKEN".to_string(), "super-secret-token".to_string());
        env.insert("ANTHROPIC_API_KEY".to_string(), "sk-ant-test".to_string());
        env.insert(
            "BURL_K8S_STEP_IMAGE".to_string(),
            "custom/rust-agent:1.2".to_string(),
        );
        LaunchSpec {
            program: "burl".to_string(),
            args: vec!["worker".to_string()],
            env,
            cwd: PathBuf::from("/tmp/burl-worktrees/job-1"),
        }
    }

    #[test]
    fn builds_hardened_docker_run_args_and_strips_control_plane_secrets() {
        let job_id = Uuid::new_v4();
        let cfg = ContainerRunnerConfig {
            engine: ContainerEngine::Docker,
            cli_binary: None,
            image: "ghcr.io/burl-dev/burl-agent:latest".to_string(),
            worktree_root: PathBuf::from("/tmp/burl-worktrees"),
            network: None,
            memory_limit: Some("4g".to_string()),
            cpu_limit: Some("2".to_string()),
            pids_limit: Some(256),
            selinux_relabel: None,
            podman_userns_keep_id: false,
            add_host_gateway: true,
            artifacts_dir: Some(PathBuf::from("/tmp/burl-artifacts")),
        };

        let (args, child_env) =
            build_container_run_invocation(&cfg, &sample_handle(job_id), &sample_launch()).unwrap();

        assert!(args.contains(&"--cap-drop=ALL".to_string()));
        assert!(args.contains(&"--security-opt=no-new-privileges".to_string()));
        assert!(args.contains(&"--add-host=host.docker.internal:host-gateway".to_string()));
        assert!(!args.contains(&"--userns=keep-id".to_string()));
        assert!(args.contains(&"256".to_string()));
        assert!(args.contains(&"4g".to_string()));
        assert!(args.contains(&"custom/rust-agent:1.2".to_string()));
        assert!(args.contains(&"/tmp/burl-worktrees/job-1:/workspace".to_string()));
        assert!(args.contains(&"/tmp/burl-artifacts:/artifacts".to_string()));

        // Secret value is NOT in argv, only `-e ANTHROPIC_API_KEY`
        assert!(!args.iter().any(|a| a.contains("sk-ant-test")));
        assert!(!args.iter().any(|a| a.contains("super-secret-token")));
        assert!(!child_env.contains_key("BURL_TOKEN"));
        assert_eq!(
            child_env.get("ANTHROPIC_API_KEY").map(String::as_str),
            Some("sk-ant-test")
        );
        assert_eq!(
            child_env.get("BURL_WORKSPACE_DIR").map(String::as_str),
            Some("/workspace")
        );
        assert_eq!(
            child_env.get("BURL_CONTROL_PLANE_URL").map(String::as_str),
            Some("http://host.docker.internal:3080")
        );
    }

    #[test]
    fn builds_rootless_podman_args_with_keep_id_selinux_and_host_containers_internal() {
        let job_id = Uuid::new_v4();
        let cfg = ContainerRunnerConfig {
            engine: ContainerEngine::Podman,
            cli_binary: None,
            image: "ghcr.io/burl-dev/burl-agent:latest".to_string(),
            worktree_root: PathBuf::from("/tmp/burl-worktrees"),
            network: Some("none".to_string()),
            memory_limit: None,
            cpu_limit: None,
            pids_limit: Some(512),
            selinux_relabel: Some("Z".to_string()),
            podman_userns_keep_id: true,
            add_host_gateway: true,
            artifacts_dir: None,
        };

        let (args, child_env) =
            build_container_run_invocation(&cfg, &sample_handle(job_id), &sample_launch()).unwrap();

        assert!(args.contains(&"--userns=keep-id".to_string()));
        assert!(!args.contains(&"--add-host=host.docker.internal:host-gateway".to_string()));
        assert!(args.contains(&"none".to_string()));
        assert!(args.contains(&"/tmp/burl-worktrees/job-1:/workspace:Z".to_string()));
        assert_eq!(
            child_env.get("BURL_CONTROL_PLANE_URL").map(String::as_str),
            Some("http://host.containers.internal:3080")
        );
    }

    #[test]
    fn rewrites_only_loopback_control_plane_urls() {
        assert_eq!(
            rewrite_control_plane_url_for_container(
                "http://localhost:3080/api",
                ContainerEngine::Podman
            ),
            "http://host.containers.internal:3080/api"
        );
        assert_eq!(
            rewrite_control_plane_url_for_container(
                "http://[::1]:3080",
                ContainerEngine::Docker
            ),
            "http://host.docker.internal:3080"
        );
        assert_eq!(
            rewrite_control_plane_url_for_container(
                "https://burl.techboredom.com",
                ContainerEngine::Podman
            ),
            "https://burl.techboredom.com"
        );
    }

    #[test]
    fn reconciles_container_states_and_parses_ips() {
        let id1 = Uuid::new_v4();
        let id2 = Uuid::new_v4();
        let id3 = Uuid::new_v4();
        let sample = format!(
            "{id1}\trunning\tUp 3 minutes\n{id2}\texited\tExited (0) 2 minutes ago\n{id3}\texited\tExited (137) 5 seconds ago\n"
        );
        let recovered = parse_reconcile_output(&sample);
        assert_eq!(recovered.len(), 3);
        assert_eq!(recovered[0].state, RecoveredJobState::Running);
        assert_eq!(
            recovered[1].state,
            RecoveredJobState::Succeeded { exit_code: Some(0) }
        );
        assert!(matches!(
            recovered[2].state,
            RecoveredJobState::Failed {
                exit_code: Some(137),
                ..
            }
        ));

        assert_eq!(
            parse_container_ip("172.17.0.3 "),
            Some(IpAddr::V4(Ipv4Addr::new(172, 17, 0, 3)))
        );
        assert_eq!(parse_container_ip("127.0.0.1"), None);
    }
}
