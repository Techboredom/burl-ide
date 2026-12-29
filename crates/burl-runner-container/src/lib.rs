use async_trait::async_trait;
use burl_core::{
    detect_podman_runtime_mode, is_allowed_launch_env, is_blocked_child_env,
    is_control_plane_secret_env, normalize_lexical_rel_path, podman_global_args,
    resolve_container_host_path, validate_auth_subpath, validate_container_image_ref,
    validate_env_key, validate_git_ref_name, AuthTerminalSpec, BurlError, ContainerExecResult,
    ContainerExecSpec, ExecOutput, JobRunner, LaunchSpec, OutputChunk, OutputStream,
    PodmanRuntimeMode, PreviewEndpoint, RecoveredJob, RecoveredJobState, RemoteTerminal, Result,
    RunSpec, RunningProcess, WorkspaceHandle, CONTROL_PLANE_SECRET_ENVS,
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
    "BURL_AUTH_SUBPATH",
    "BURL_USER_HOME_SUBPATH",
    "BURL_USER_HOME_DIR",
];

const MAX_EXEC_OUTPUT_BYTES: usize = 8 * 1024 * 1024;
const DEFAULT_CONTAINER_MEMORY: &str = "4g";
const DEFAULT_CONTAINER_CPUS: &str = "2";
const DEFAULT_CONTAINER_PIDS: u32 = 512;
const DEFAULT_CONTAINER_USER: &str = "10001:10001";

fn scrubbed_command(program: &str) -> Command {
    let mut cmd = Command::new(program);
    for secret in CONTROL_PLANE_SECRET_ENVS {
        cmd.env_remove(secret);
    }
    for (k, _) in std::env::vars_os() {
        if is_control_plane_secret_env(&k.to_string_lossy()) {
            cmd.env_remove(&k);
        }
    }
    cmd.kill_on_drop(true);
    cmd
}

fn validate_resource_quantity(raw: &str, label: &str) -> Result<String> {
    let s = raw.trim();
    if s.is_empty()
        || s.len() > 32
        || s.starts_with('-')
        || !s
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.')
    {
        return Err(BurlError::InvalidRequest(format!(
            "invalid container {label} limit '{raw}'"
        )));
    }
    Ok(s.to_string())
}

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

    /// Infers the container engine from an explicit `--container-cli` binary path/name,
    /// or auto-detects the available host engine (Docker with active socket, else Podman).
    pub fn detect(cli_override: Option<&str>) -> Self {
        if let Some(cli) = cli_override.map(str::trim).filter(|s| !s.is_empty()) {
            return Self::from_cli_name(cli);
        }
        if let Some(detected) = LocalWorktreeRunner::detect_container_cli() {
            return Self::from_cli_name(&detected);
        }
        Self::Docker
    }

    fn from_cli_name(cli: &str) -> Self {
        let base = Path::new(cli)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(cli)
            .to_ascii_lowercase();
        if base.contains("podman") {
            Self::Podman
        } else {
            Self::Docker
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
    /// Optional host provider-auth directory bind-mounted (scoped by `BURL_AUTH_SUBPATH`) to `/burl-auth`.
    pub auth_store_dir: Option<PathBuf>,
    /// Optional host root for persistent per-user virtual home drives (`users/<uid>` / `shared`),
    /// bind-mounted to `/home/burl` when `!ephemeral_home`.
    pub home_drives_dir: Option<PathBuf>,
    /// When `true`, skip mounting persistent virtual home drives into job containers.
    pub ephemeral_home: bool,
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
            // Reap stopped container once exit status is collected
            let _ = scrubbed_command(&wait_cli)
                .args(["rm", "-f", &wait_name])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .await;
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
    validate_container_image_ref(&cfg.image)?;
    if let Some(ref relabel) = cfg.selinux_relabel {
        if relabel != "Z" && relabel != "z" {
            return Err(BurlError::InvalidRequest(format!(
                "invalid SELinux relabel option '{relabel}' (expected 'Z' or 'z')"
            )));
        }
    }
    if let Some(ref net) = cfg.network {
        let trimmed = net.trim();
        if trimmed.is_empty()
            || trimmed.starts_with('-')
            || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(BurlError::InvalidRequest(format!(
                "invalid container network '{net}'"
            )));
        }
    }
    if let Some(ref mem) = cfg.memory_limit {
        validate_resource_quantity(mem, "memory")?;
    }
    if let Some(ref cpu) = cfg.cpu_limit {
        validate_resource_quantity(cpu, "cpu")?;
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

fn format_bind_mount(
    host: &Path,
    container: &str,
    selinux_relabel: Option<&str>,
) -> Result<String> {
    let host_str = host.to_string_lossy();
    if host_str.is_empty()
        || host_str.contains(':')
        || host_str.chars().any(|c| c.is_control())
    {
        return Err(BurlError::InvalidRequest(format!(
            "invalid host bind-mount path '{}'",
            host.display()
        )));
    }
    Ok(match selinux_relabel {
        Some(opt) if opt == "Z" || opt == "z" => {
            format!("{host_str}:{container}:{opt}")
        }
        _ => format!("{host_str}:{container}"),
    })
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

    validate_container_image_ref(image)?;

    let memory = validate_resource_quantity(
        launch
            .env
            .get("BURL_K8S_STEP_MEMORY_LIMIT")
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| config.memory_limit.as_deref().map(str::trim).filter(|s| !s.is_empty()))
            .unwrap_or(DEFAULT_CONTAINER_MEMORY),
        "memory",
    )?;

    let cpus = validate_resource_quantity(
        launch
            .env
            .get("BURL_K8S_STEP_CPU_LIMIT")
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| config.cpu_limit.as_deref().map(str::trim).filter(|s| !s.is_empty()))
            .unwrap_or(DEFAULT_CONTAINER_CPUS),
        "cpu",
    )?;

    let pids = config
        .pids_limit
        .filter(|&p| p > 0)
        .unwrap_or(DEFAULT_CONTAINER_PIDS);

    let podman_mode = if config.engine == ContainerEngine::Podman {
        detect_podman_runtime_mode()
    } else {
        PodmanRuntimeMode::Host
    };
    let is_nested_podman = matches!(podman_mode, PodmanRuntimeMode::Nested { .. });

    let mut args = if config.engine == ContainerEngine::Podman {
        podman_global_args(&podman_mode)
    } else {
        Vec::new()
    };
    args.extend([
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
        "--pids-limit".to_string(),
        pids.to_string(),
        "--memory".to_string(),
        memory,
        "--cpus".to_string(),
        cpus,
    ]);

    if let PodmanRuntimeMode::Nested {
        cgroups_disabled: true,
        ..
    } = &podman_mode
    {
        args.push("--cgroups=disabled".to_string());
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

    // Engine-specific ergonomics & non-root execution
    match config.engine {
        ContainerEngine::Podman => match &podman_mode {
            PodmanRuntimeMode::Nested { keep_id, .. } => {
                if *keep_id && config.podman_userns_keep_id {
                    args.push("--userns=keep-id".to_string());
                }
            }
            _ => {
                if config.podman_userns_keep_id {
                    args.push("--userns=keep-id".to_string());
                } else {
                    args.push("--user".to_string());
                    args.push(DEFAULT_CONTAINER_USER.to_string());
                }
            }
        },
        ContainerEngine::Docker => {
            args.push("--user".to_string());
            args.push(DEFAULT_CONTAINER_USER.to_string());
            if config.add_host_gateway && !is_network_none {
                args.push("--add-host=host.docker.internal:host-gateway".to_string());
            }
        }
    }

    let relabel = config.selinux_relabel.as_deref();
    // Mount ONLY the isolated per-job workspace at `/workspace`.
    // Host repository `.git` directories are NEVER bind-mounted into containers;
    // ContainerRunner::provision creates a self-contained clone inside `handle.path`.
    args.push("-v".to_string());
    let host_ws = if is_nested_podman {
        handle.path.clone()
    } else {
        resolve_container_host_path(&handle.path)
    };
    args.push(format_bind_mount(&host_ws, "/workspace", relabel)?);

    // Optional pipeline artifacts directory bind-mount — strictly scoped to the current run_id
    if let Some(ref artifacts_dir) = config.artifacts_dir {
        if let Some(run_id) = launch
            .env
            .get("BURL_PIPELINE_RUN_ID")
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| {
                !s.is_empty()
                    && s.len() <= 128
                    && s.chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            })
        {
            let run_dir = artifacts_dir.join(run_id);
            args.push("-v".to_string());
            args.push(format_bind_mount(&run_dir, "/artifacts", relabel)?);
        }
    }

    // Optional shared/personal provider-auth directory bind-mounted at `/burl-auth`
    let mut mounted_home_burl = false;
    if let Some(ref home_root) = config.home_drives_dir {
        if !config.ephemeral_home {
            if let Some(raw_subpath) = launch.env.get("BURL_USER_HOME_SUBPATH") {
                let subpath = validate_auth_subpath(raw_subpath)?;
                let host_home_dir = if is_nested_podman {
                    home_root.join(&subpath)
                } else {
                    resolve_container_host_path(&home_root.join(&subpath))
                };
                let home_relabel = relabel.map(|_| "z");
                args.push("-v".to_string());
                args.push(format_bind_mount(&host_home_dir, "/home/burl", home_relabel)?);
                mounted_home_burl = true;
            }
        }
    }

    let mut mounted_auth_burl = false;
    if let Some(ref auth_root) = config.auth_store_dir {
        if let Some(raw_subpath) = launch.env.get("BURL_AUTH_SUBPATH") {
            let subpath = validate_auth_subpath(raw_subpath)?;
            let host_auth_dir = if is_nested_podman {
                auth_root.join(&subpath)
            } else {
                resolve_container_host_path(&auth_root.join(&subpath))
            };
            // Use shared SELinux relabel (`z`) when SELinux relabeling is enabled so
            // concurrent job containers can share the provider-auth directory safely.
            let auth_relabel = relabel.map(|_| "z");
            args.push("-v".to_string());
            args.push(format_bind_mount(&host_auth_dir, "/burl-auth", auth_relabel)?);
            mounted_auth_burl = true;
        }
    }

    // Optional custom CA certificate file bind-mounted read-only at `/burl-ca.crt`
    let mut mounted_ca_cert = false;
    if let Some(raw_ca) = launch
        .env
        .get("BURL_CA_CERT")
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let ca_path = Path::new(raw_ca);
        if ca_path.is_file() {
            let host_ca = if is_nested_podman {
                ca_path.to_path_buf()
            } else {
                resolve_container_host_path(ca_path)
            };
            let host_ca_str = host_ca.to_string_lossy();
            if !host_ca_str.is_empty()
                && !host_ca_str.contains(':')
                && !host_ca_str.chars().any(|c| c.is_control())
            {
                let mount = match relabel {
                    Some(_) => format!("{host_ca_str}:/burl-ca.crt:ro,z"),
                    None => format!("{host_ca_str}:/burl-ca.crt:ro"),
                };
                args.push("-v".to_string());
                args.push(mount);
                mounted_ca_cert = true;
            }
        }
    }

    args.push("-w".to_string());
    args.push("/workspace".to_string());

    // Clear any image ENTRYPOINT so `launch.program` + `launch.args` execute directly
    args.push("--entrypoint".to_string());
    args.push(String::new());

    // Collect sanitized environment variables; pass keys via `-e KEY` and values via child env
    let mut child_env: HashMap<String, String> = HashMap::new();
    let mut sorted_keys: Vec<&String> = launch.env.keys().collect();
    sorted_keys.sort();
    for key in sorted_keys {
        if !is_allowed_launch_env(&launch.program, &launch.args, key)
            || RUNNER_INTERNAL_ENVS
                .iter()
                .any(|k| k.eq_ignore_ascii_case(key))
        {
            continue;
        }
        let raw_val = &launch.env[key];
        if raw_val.contains('\0') {
            continue;
        }
        let val = if key == "BURL_WORKSPACE_DIR" {
            "/workspace".to_string()
        } else if key == "BURL_CONTROL_PLANE_URL" {
            rewrite_control_plane_url_for_container(raw_val, config.engine)
        } else if key == "BURL_CA_CERT" && mounted_ca_cert {
            "/burl-ca.crt".to_string()
        } else {
            raw_val.clone()
        };
        args.push("-e".to_string());
        args.push(key.clone());
        child_env.insert(key.clone(), val);
    }

    if !child_env.contains_key("HOME") {
        if mounted_home_burl {
            args.push("-e".to_string());
            args.push("HOME".to_string());
            child_env.insert("HOME".to_string(), "/home/burl".to_string());
        } else if mounted_auth_burl {
            args.push("-e".to_string());
            args.push("HOME".to_string());
            child_env.insert("HOME".to_string(), "/burl-auth".to_string());
        }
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
        let engine_label = self.config.engine.as_str();
        if !spec.repo_path.exists() {
            return Err(BurlError::Runner(format!(
                "repository path does not exist: {}",
                spec.repo_path.display()
            )));
        }

        // Detect whether target is a git repository with a HEAD commit.
        // If so, create a standalone local clone (--no-hardlinks) inside `worktree_root/<job_id>`
        // so the container NEVER needs a bind-mount to the host repository's `.git` directory.
        let top_out = scrubbed_command("git")
            .arg("-C")
            .arg(&spec.repo_path)
            .args(["rev-parse", "--show-toplevel"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
            .await
            .ok();

        let repo_root = top_out
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);

        if let Some(repo_root) = repo_root {
            let has_head = scrubbed_command("git")
                .arg("-C")
                .arg(&repo_root)
                .args(["rev-parse", "--verify", "HEAD"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .await
                .map(|s| s.success())
                .unwrap_or(false);

            if has_head {
                let owner_dir = match spec.owner_user_id {
                    Some(uid) => {
                        let d = self.config.worktree_root.join("users").join(uid.to_string());
                        burl_core::ensure_private_dir(&d)?;
                        d
                    }
                    None => {
                        let d = self.config.worktree_root.join("shared");
                        std::fs::create_dir_all(&d)?;
                        d
                    }
                };
                let clone_dir = owner_dir.join(spec.job_id.to_string());
                if clone_dir.exists() {
                    let _ = tokio::fs::remove_dir_all(&clone_dir).await;
                }
                let short_id = &spec.job_id.to_string()[..8];
                let branch = format!("burl/{short_id}");
                let base_ref = spec
                    .base_branch
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                if let Some(base) = base_ref {
                    validate_git_ref_name(base)?;
                }

                let mut clone_cmd = scrubbed_command("git");
                clone_cmd.args(["clone", "--no-hardlinks"]);
                if let Some(base) = base_ref {
                    clone_cmd.args(["--branch", base]);
                }
                clone_cmd
                    .arg("--")
                    .arg(&repo_root)
                    .arg(&clone_dir)
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped());

                let out = clone_cmd.output().await?;
                if !out.status.success() {
                    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                    return Err(BurlError::Runner(format!(
                        "failed to clone isolated container workspace: {stderr}"
                    )));
                }

                // Check out isolated job branch inside the standalone clone
                let co = scrubbed_command("git")
                    .arg("-C")
                    .arg(&clone_dir)
                    .args(["checkout", "-B", &branch])
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .output()
                    .await?;
                if !co.status.success() {
                    let stderr = String::from_utf8_lossy(&co.stderr).trim().to_string();
                    return Err(BurlError::Runner(format!(
                        "failed to checkout branch '{branch}' in container workspace: {stderr}"
                    )));
                }

                // Point `origin` to upstream URL of parent repo if available (avoid leaking host path)
                if let Ok(origin_out) = scrubbed_command("git")
                    .arg("-C")
                    .arg(&repo_root)
                    .args(["remote", "get-url", "origin"])
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .output()
                    .await
                {
                    if origin_out.status.success() {
                        let upstream = String::from_utf8_lossy(&origin_out.stdout)
                            .trim()
                            .to_string();
                        if !upstream.is_empty() && !upstream.starts_with('-') {
                            let _ = scrubbed_command("git")
                                .arg("-C")
                                .arg(&clone_dir)
                                .args(["remote", "set-url", "origin", "--", &upstream])
                                .stdin(Stdio::null())
                                .stdout(Stdio::null())
                                .stderr(Stdio::null())
                                .status()
                                .await;
                        }
                    }
                }

                let base_label = base_ref.unwrap_or("HEAD");
                return Ok(WorkspaceHandle {
                    job_id: spec.job_id,
                    path: clone_dir,
                    repo_root: Some(repo_root),
                    base_branch: spec.base_branch.clone(),
                    branch: Some(branch.clone()),
                    is_worktree: false,
                    note: Some(format!(
                        "Standalone isolated git clone on branch '{branch}' from '{base_label}'; isolated in {engine_label} container"
                    )),
                });
            }
        }

        let mut handle = self.local_worktrees.provision(spec).await?;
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

        if let Some(ref artifacts_dir) = self.config.artifacts_dir {
            if let Some(run_id) = launch
                .env
                .get("BURL_PIPELINE_RUN_ID")
                .map(String::as_str)
                .map(str::trim)
                .filter(|s| {
                    !s.is_empty()
                        && s.len() <= 128
                        && s.chars()
                            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
                })
            {
                let _ = tokio::fs::create_dir_all(artifacts_dir.join(run_id)).await;
            }
        }

        if let Some(ref home_root) = self.config.home_drives_dir {
            if !self.config.ephemeral_home {
                if let Some(raw_subpath) = launch.env.get("BURL_USER_HOME_SUBPATH") {
                    if let Ok(subpath) = validate_auth_subpath(raw_subpath) {
                        let _ = burl_core::ensure_private_dir(&home_root.join(subpath));
                    }
                }
            }
        }

        if let Some(ref auth_root) = self.config.auth_store_dir {
            if let Some(raw_subpath) = launch.env.get("BURL_AUTH_SUBPATH") {
                if let Ok(subpath) = validate_auth_subpath(raw_subpath) {
                    let _ = tokio::fs::create_dir_all(auth_root.join(subpath)).await;
                }
            }
        }

        let mut cmd = scrubbed_command(&bin);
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
        // Clean up any ephemeral build/test containers spawned for this job
        if let Ok(out) = scrubbed_command(bin)
            .args([
                "ps",
                "-aq",
                "--filter",
                &format!("label=burl.dev/parent-job-id={job_id}"),
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
            .await
        {
            for cid in String::from_utf8_lossy(&out.stdout)
                .lines()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let _ = scrubbed_command(bin)
                    .args(["rm", "-f", cid])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .await;
            }
        }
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
        let _ = scrubbed_command(bin)
            .args(["rm", "-f", &container_name])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
        if handle.is_worktree {
            self.local_worktrees.cleanup(handle).await?;
        } else if handle.path.starts_with(&self.config.worktree_root) && handle.path.exists() {
            let path = handle.path.clone();
            let _ = tokio::task::spawn_blocking(move || std::fs::remove_dir_all(path)).await;
        }
        Ok(())
    }

    async fn open_terminal(
        &self,
        job_id: Uuid,
        cols: u16,
        rows: u16,
    ) -> Result<Option<RemoteTerminal>> {
        let container_name = container_name_for_job(job_id);
        if !self.is_container_running(&container_name).await {
            // Never fall back to a host PTY when running in container isolation mode.
            return Err(BurlError::InvalidState(format!(
                "container '{container_name}' is not running; interactive terminal requires a running container"
            )));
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
        for (k, _) in std::env::vars_os() {
            if is_control_plane_secret_env(&k.to_string_lossy()) {
                cmd.env_remove(k.to_string_lossy().as_ref());
            }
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

        let child = pair.slave.spawn_command(cmd).map_err(|e| {
            BurlError::Runner(format!(
                "failed to spawn '{bin} exec -it {container_name}': {e}"
            ))
        })?;
        drop(pair.slave);
        let child_handle = Arc::new(std::sync::Mutex::new(Some(child)));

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
        let reader_child = Arc::clone(&child_handle);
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
            if let Ok(mut guard) = reader_child.lock() {
                if let Some(mut c) = guard.take() {
                    let _ = c.kill();
                    let _ = c.wait();
                }
            }
        });

        // Writer + resize task; kills exec child immediately when client disconnects
        let writer_child = Arc::clone(&child_handle);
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
            drop(writer);
            drop(master);
            let _ = tokio::task::spawn_blocking(move || {
                if let Ok(mut guard) = writer_child.lock() {
                    if let Some(mut c) = guard.take() {
                        let _ = c.kill();
                        let _ = c.wait();
                    }
                }
            })
            .await;
        });

        Ok(Some(RemoteTerminal {
            output_rx,
            input_tx,
            resize_tx,
        }))
    }

    async fn open_auth_terminal(&self, spec: AuthTerminalSpec) -> Result<Option<RemoteTerminal>> {
        let Some(ref auth_root) = self.config.auth_store_dir else {
            return Err(BurlError::InvalidState(
                "provider auth storage directory is not configured on container runner".to_string(),
            ));
        };
        let subpath = validate_auth_subpath(&spec.auth_subpath)?;
        let host_auth_dir = auth_root.join(&subpath);
        tokio::fs::create_dir_all(&host_auth_dir).await?;

        let image = spec
            .image_override
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| self.config.image.trim());
        validate_container_image_ref(image)?;

        let bin = self.cli_bin().to_string();
        let short = &spec.session_id.simple().to_string()[..12];
        let container_name = format!("burl-auth-{short}");

        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(PtySize {
                rows: spec.rows.max(4),
                cols: spec.cols.max(20),
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| BurlError::Runner(format!("failed to open auth container PTY: {e}")))?;

        let mut cmd = CommandBuilder::new(&bin);
        for secret in CONTROL_PLANE_SECRET_ENVS {
            cmd.env_remove(secret);
        }
        for (k, _) in std::env::vars_os() {
            if is_control_plane_secret_env(&k.to_string_lossy()) {
                cmd.env_remove(k.to_string_lossy().as_ref());
            }
        }

        let mut run_args = vec![
            "run".to_string(),
            "--rm".to_string(),
            "-it".to_string(),
            "--init".to_string(),
            "--name".to_string(),
            container_name.clone(),
            "--label".to_string(),
            format!("{MANAGED_BY_LABEL}=burl"),
            "--label".to_string(),
            "burl.component=provider-auth".to_string(),
            "--cap-drop=ALL".to_string(),
            "--security-opt=no-new-privileges".to_string(),
            "--pids-limit".to_string(),
            "128".to_string(),
            "--memory".to_string(),
            "1g".to_string(),
            "--cpus".to_string(),
            "1".to_string(),
        ];

        match self.config.engine {
            ContainerEngine::Podman => {
                if self.config.podman_userns_keep_id {
                    run_args.push("--userns=keep-id".to_string());
                } else {
                    run_args.push("--user".to_string());
                    run_args.push(DEFAULT_CONTAINER_USER.to_string());
                }
            }
            ContainerEngine::Docker => {
                run_args.push("--user".to_string());
                run_args.push(DEFAULT_CONTAINER_USER.to_string());
            }
        }

        let auth_relabel = self.config.selinux_relabel.as_deref().map(|_| "z");
        run_args.push("-v".to_string());
        run_args.push(format_bind_mount(&host_auth_dir, "/burl-auth", auth_relabel)?);
        run_args.push("-w".to_string());
        run_args.push("/burl-auth".to_string());
        run_args.push("--entrypoint".to_string());
        run_args.push(String::new());

        let mut env_keys: Vec<&String> = spec.env.keys().collect();
        env_keys.sort();
        for key in env_keys {
            if is_control_plane_secret_env(key)
                || is_blocked_child_env(key)
                || validate_env_key(key).is_err()
            {
                continue;
            }
            let val = &spec.env[key];
            if val.contains('\0') {
                continue;
            }
            run_args.push("-e".to_string());
            run_args.push(key.clone());
            cmd.env(key, val);
        }
        run_args.push("-e".to_string());
        run_args.push("TERM=xterm-256color".to_string());
        run_args.push("-e".to_string());
        run_args.push("COLORTERM=truecolor".to_string());

        run_args.push(image.to_string());
        run_args.push(spec.program.clone());
        run_args.extend(spec.args.iter().cloned());

        cmd.args(&run_args);

        let child = pair.slave.spawn_command(cmd).map_err(|e| {
            BurlError::Runner(format!(
                "failed to spawn auth login container '{container_name}': {e}"
            ))
        })?;
        drop(pair.slave);
        let child_handle = Arc::new(std::sync::Mutex::new(Some(child)));

        let mut reader = pair
            .master
            .try_clone_reader()
            .map_err(|e| BurlError::Runner(format!("failed to clone auth PTY reader: {e}")))?;
        let mut writer = pair
            .master
            .take_writer()
            .map_err(|e| BurlError::Runner(format!("failed to take auth PTY writer: {e}")))?;
        let master = pair.master;

        let (output_tx, output_rx) = mpsc::channel::<Vec<u8>>(256);
        let (input_tx, mut input_rx) = mpsc::channel::<Vec<u8>>(256);
        let (resize_tx, mut resize_rx) = mpsc::channel::<(u16, u16)>(32);

        let reader_child = Arc::clone(&child_handle);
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
            if let Ok(mut guard) = reader_child.lock() {
                if let Some(mut c) = guard.take() {
                    let _ = c.kill();
                    let _ = c.wait();
                }
            }
        });

        let writer_child = Arc::clone(&child_handle);
        let cleanup_bin = bin.clone();
        let cleanup_name = container_name.clone();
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
            drop(writer);
            drop(master);
            let _ = tokio::task::spawn_blocking(move || {
                if let Ok(mut guard) = writer_child.lock() {
                    if let Some(mut c) = guard.take() {
                        let _ = c.kill();
                        let _ = c.wait();
                    }
                }
            })
            .await;
            let _ = scrubbed_command(&cleanup_bin)
                .args(["rm", "-f", &cleanup_name])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .await;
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
        let mut cmd = scrubbed_command(bin);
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

        let stdin_pipe = child.stdin.take();
        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();
        let (_, stdout, stderr, status) = tokio::join!(
            async {
                if let (Some(bytes), Some(mut pipe)) = (stdin_bytes, stdin_pipe) {
                    let _ = pipe.write_all(&bytes).await;
                    let _ = pipe.shutdown().await;
                }
            },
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
            return Err(BurlError::InvalidState(format!(
                "container '{container_name}' is not running; preview requires a running container"
            )));
        }
        let out = scrubbed_command(self.cli_bin())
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
            .map_err(|e| {
                BurlError::Runner(format!(
                    "failed to inspect container IP for '{container_name}': {e}"
                ))
            })?;
        if out.status.success() {
            if let Some(ip) = parse_container_ip(&String::from_utf8_lossy(&out.stdout)) {
                return Ok(PreviewEndpoint::PodIp(ip));
            }
        }
        Err(BurlError::InvalidState(format!(
            "container '{container_name}' has no routable container network IP for preview"
        )))
    }

    async fn run_ephemeral_container(
        &self,
        spec: ContainerExecSpec,
    ) -> Result<ContainerExecResult> {
        let started = std::time::Instant::now();
        validate_container_image_ref(&spec.image)?;
        if !spec.workspace_path.exists() {
            return Err(BurlError::InvalidState(format!(
                "workspace path does not exist: {}",
                spec.workspace_path.display()
            )));
        }

        let workdir = match spec
            .workdir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != ".")
        {
            Some(rel) => {
                let clean = normalize_lexical_rel_path(rel)?;
                if clean == "." || clean.is_empty() {
                    "/workspace".to_string()
                } else {
                    format!("/workspace/{clean}")
                }
            }
            None => "/workspace".to_string(),
        };

        let container_name = format!(
            "burl-exec-{}-{}",
            &spec.job_id.simple().to_string()[..8],
            &spec.exec_id.simple().to_string()[..8]
        );
        let pids = self.config.pids_limit.unwrap_or(DEFAULT_CONTAINER_PIDS);
        let memory = spec
            .memory_limit
            .clone()
            .or_else(|| self.config.memory_limit.clone())
            .unwrap_or_else(|| DEFAULT_CONTAINER_MEMORY.to_string());
        let cpus = spec
            .cpu_limit
            .clone()
            .or_else(|| self.config.cpu_limit.clone())
            .unwrap_or_else(|| DEFAULT_CONTAINER_CPUS.to_string());

        let podman_mode = if self.config.engine == ContainerEngine::Podman {
            detect_podman_runtime_mode()
        } else {
            PodmanRuntimeMode::Host
        };
        let is_nested_podman = matches!(podman_mode, PodmanRuntimeMode::Nested { .. });

        let mut args = if self.config.engine == ContainerEngine::Podman {
            podman_global_args(&podman_mode)
        } else {
            Vec::new()
        };
        args.extend([
            "run".to_string(),
            "--rm".to_string(),
            "--name".to_string(),
            container_name.clone(),
            "--label".to_string(),
            format!("{MANAGED_BY_LABEL}=burl"),
            "--label".to_string(),
            format!("burl.dev/parent-job-id={}", spec.job_id),
            "--label".to_string(),
            format!("burl.dev/exec-id={}", spec.exec_id),
            "--security-opt=no-new-privileges".to_string(),
            "--cap-drop=ALL".to_string(),
            "--read-only".to_string(),
            "--pids-limit".to_string(),
            pids.to_string(),
            "--memory".to_string(),
            memory,
            "--cpus".to_string(),
            cpus,
            "--tmpfs".to_string(),
            "/tmp:rw,exec,size=4g".to_string(),
        ]);

        if let PodmanRuntimeMode::Nested {
            cgroups_disabled: true,
            ..
        } = &podman_mode
        {
            args.push("--cgroups=disabled".to_string());
        }

        if let Some(ref net) = self.config.network {
            let trimmed = net.trim();
            if !trimmed.is_empty() {
                args.push("--network".to_string());
                args.push(trimmed.to_string());
            }
        }

        match self.config.engine {
            ContainerEngine::Podman => match &podman_mode {
                PodmanRuntimeMode::Nested { keep_id, .. } => {
                    if *keep_id && self.config.podman_userns_keep_id {
                        args.push("--userns=keep-id".to_string());
                    }
                }
                _ => {
                    if self.config.podman_userns_keep_id {
                        args.push("--userns=keep-id".to_string());
                    } else {
                        args.push("--user".to_string());
                        args.push(DEFAULT_CONTAINER_USER.to_string());
                    }
                }
            },
            ContainerEngine::Docker => {
                args.push("--user".to_string());
                args.push(DEFAULT_CONTAINER_USER.to_string());
            }
        }

        let host_ws = if is_nested_podman {
            spec.workspace_path.clone()
        } else {
            resolve_container_host_path(&spec.workspace_path)
        };
        let relabel = self.config.selinux_relabel.as_deref().map(|_| "z");
        args.push("-v".to_string());
        args.push(format_bind_mount(&host_ws, "/workspace", relabel)?);
        args.push("-w".to_string());
        args.push(workdir);

        for (k, v) in [
            ("HOME", "/tmp/home"),
            ("CARGO_HOME", "/tmp/cargo"),
            ("PIP_CACHE_DIR", "/tmp/pip-cache"),
            ("UV_CACHE_DIR", "/tmp/uv-cache"),
            ("GOCACHE", "/tmp/go-cache"),
            ("GOMODCACHE", "/tmp/go-mod"),
            ("XDG_CACHE_HOME", "/tmp/.cache"),
            ("XDG_CONFIG_HOME", "/tmp/.config"),
            ("NO_COLOR", "1"),
            ("TERM", "dumb"),
        ] {
            args.push("-e".to_string());
            args.push(format!("{k}={v}"));
        }

        for (k, v) in &spec.env {
            if validate_env_key(k).is_ok()
                && !is_control_plane_secret_env(k)
                && !is_blocked_child_env(k)
                && !k.eq_ignore_ascii_case("BURL_JOB_EXEC_TOKEN")
                && !k.eq_ignore_ascii_case("BURL_JOB_SPAWN_TOKEN")
                && !k.eq_ignore_ascii_case("BURL_JOB_SLURM_TOKEN")
                && !v.contains('\0')
            {
                args.push("-e".to_string());
                args.push(format!("{k}={v}"));
            }
        }

        args.push(spec.image.clone());
        args.push("/bin/sh".to_string());
        args.push("-c".to_string());
        args.push(
            "mkdir -p /tmp/home /tmp/cargo /tmp/pip-cache /tmp/uv-cache /tmp/.cache /tmp/.config /tmp/go-cache /tmp/go-mod && exec /bin/sh -c \"$1\""
                .to_string(),
        );
        args.push("burl-exec".to_string());
        args.push(spec.command.clone());

        let timeout_dur = std::time::Duration::from_secs(spec.timeout_secs.clamp(10, 1800));
        let mut cmd = scrubbed_command(self.cli_bin());
        cmd.args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let run_res = tokio::time::timeout(timeout_dur, cmd.output()).await;
        match run_res {
            Ok(Ok(out)) => {
                let mut combined = String::from_utf8_lossy(&out.stdout).to_string();
                let stderr = String::from_utf8_lossy(&out.stderr);
                if !stderr.is_empty() {
                    if !combined.is_empty() && !combined.ends_with('\n') {
                        combined.push('\n');
                    }
                    combined.push_str(&stderr);
                }
                if combined.len() > 256 * 1024 {
                    combined.truncate(256 * 1024);
                    combined.push_str("\n… [truncated]");
                }
                Ok(ContainerExecResult {
                    image: spec.image,
                    exit_code: out.status.code().unwrap_or(1),
                    output: combined,
                    timed_out: false,
                    duration_ms: started.elapsed().as_millis() as u64,
                })
            }
            Ok(Err(e)) => Err(BurlError::Runner(format!(
                "failed to run ephemeral container '{}': {e}",
                spec.image
            ))),
            Err(_) => {
                let _ = scrubbed_command(self.cli_bin())
                    .args(["rm", "-f", &container_name])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .await;
                Ok(ContainerExecResult {
                    image: spec.image,
                    exit_code: 124,
                    output: format!(
                        "[burl container-exec timed out after {}s]",
                        timeout_dur.as_secs()
                    ),
                    timed_out: true,
                    duration_ms: started.elapsed().as_millis() as u64,
                })
            }
        }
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
        env.insert("BURL_PIPELINE_RUN_ID".to_string(), "run-abc123".to_string());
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
            auth_store_dir: Some(PathBuf::from("/tmp/burl-provider-auth")),
            home_drives_dir: Some(PathBuf::from("/tmp/burl-homes")),
            ephemeral_home: false,
        };

        let mut launch = sample_launch();
        launch
            .env
            .insert("BURL_AUTH_SUBPATH".to_string(), "shared".to_string());
        let uid = Uuid::new_v4();
        launch.env.insert(
            "BURL_USER_HOME_SUBPATH".to_string(),
            format!("users/{uid}"),
        );

        let (args, child_env) =
            build_container_run_invocation(&cfg, &sample_handle(job_id), &launch).unwrap();

        assert!(args.contains(&"--cap-drop=ALL".to_string()));
        assert!(args.contains(&"--security-opt=no-new-privileges".to_string()));
        assert!(args.contains(&"--add-host=host.docker.internal:host-gateway".to_string()));
        assert!(!args.contains(&"--userns=keep-id".to_string()));
        assert!(args.contains(&"256".to_string()));
        assert!(args.contains(&"4g".to_string()));
        assert!(args.contains(&"custom/rust-agent:1.2".to_string()));
        assert!(args.contains(&"/tmp/burl-worktrees/job-1:/workspace".to_string()));
        assert!(args.contains(&"/tmp/burl-artifacts/run-abc123:/artifacts".to_string()));
        assert!(args.contains(&"/tmp/burl-provider-auth/shared:/burl-auth".to_string()));
        assert!(args.contains(&format!("/tmp/burl-homes/users/{uid}:/home/burl")));
        assert!(!child_env.contains_key("BURL_AUTH_SUBPATH"));
        assert!(!child_env.contains_key("BURL_USER_HOME_SUBPATH"));
        assert_eq!(child_env.get("HOME").map(String::as_str), Some("/home/burl"));
        assert!(args.contains(&"10001:10001".to_string()));
        // Without BURL_PIPELINE_RUN_ID, root artifacts dir must NOT be mounted
        let mut no_run_launch = sample_launch();
        no_run_launch.env.remove("BURL_PIPELINE_RUN_ID");
        let (no_run_args, _) =
            build_container_run_invocation(&cfg, &sample_handle(job_id), &no_run_launch).unwrap();
        assert!(!no_run_args.iter().any(|a| a.contains("/artifacts")));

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
            auth_store_dir: None,
            home_drives_dir: None,
            ephemeral_home: false,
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

    #[test]
    fn detects_container_engine_from_cli_override() {
        assert_eq!(
            ContainerEngine::detect(Some("/usr/bin/podman")),
            ContainerEngine::Podman
        );
        assert_eq!(
            ContainerEngine::detect(Some("podman-remote")),
            ContainerEngine::Podman
        );
        assert_eq!(
            ContainerEngine::detect(Some("/usr/local/bin/docker")),
            ContainerEngine::Docker
        );
        assert_eq!(
            ContainerEngine::detect(Some("nerdctl")),
            ContainerEngine::Docker
        );
    }
}
