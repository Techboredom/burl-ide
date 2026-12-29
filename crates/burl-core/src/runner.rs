use crate::error::{BurlError, Result};
use crate::event::OutputStream;
use crate::security::validate_container_image_ref;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::net::IpAddr;
use std::path::PathBuf;
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct RunSpec {
    pub job_id: Uuid,
    pub repo_path: PathBuf,
    pub base_branch: Option<String>,
    /// Owner user ID for per-user workspace partitioning (`users/<uuid>/<job-id>`).
    pub owner_user_id: Option<Uuid>,
    /// When `true`, local runners create a standalone `--no-hardlinks` git clone instead of
    /// a `git worktree`, eliminating any shared parent `.git` bind-mount across users.
    pub isolated_clone: bool,
}

#[derive(Debug, Clone)]
pub struct WorkspaceHandle {
    pub job_id: Uuid,
    pub path: PathBuf,
    pub repo_root: Option<PathBuf>,
    pub base_branch: Option<String>,
    pub branch: Option<String>,
    pub is_worktree: bool,
    pub note: Option<String>,
}

#[derive(Debug, Clone)]
pub struct LaunchSpec {
    pub program: String,
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
    pub cwd: PathBuf,
}

#[derive(Debug, Clone)]
pub struct OutputChunk {
    pub stream: OutputStream,
    pub line: String,
}

pub struct RunningProcess {
    pub output_rx: mpsc::Receiver<OutputChunk>,
    pub exit_rx: oneshot::Receiver<Result<Option<i32>>>,
}

/// Bidirectional interactive terminal stream attached to a remote runner environment
/// (for example, a Kubernetes Pod container via `pods/exec`).
pub struct RemoteTerminal {
    pub output_rx: mpsc::Receiver<Vec<u8>>,
    pub input_tx: mpsc::Sender<Vec<u8>>,
    pub resize_tx: mpsc::Sender<(u16, u16)>,
}

/// Specification for spawning an interactive provider-account CLI login terminal
/// inside a remote/containerized runner with shared provider auth storage mounted.
#[derive(Debug, Clone)]
pub struct AuthTerminalSpec {
    pub session_id: Uuid,
    pub program: String,
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
    /// Validated auth storage subpath (`"shared"` or `"users/<uuid>"`).
    pub auth_subpath: String,
    /// Optional container image override (defaults to the runner's configured agent image).
    pub image_override: Option<String>,
    pub cols: u16,
    pub rows: u16,
}

/// Output captured from a one-shot non-interactive command run inside a remote runner
/// (for example, Kubernetes `pods/exec` workspace file/git proxying).
#[derive(Debug, Clone)]
pub struct ExecOutput {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub exit_code: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecoveredJobState {
    Running,
    Succeeded {
        exit_code: Option<i32>,
    },
    Failed {
        exit_code: Option<i32>,
        message: Option<String>,
    },
}

#[derive(Debug, Clone)]
pub struct RecoveredJob {
    pub job_id: Uuid,
    pub state: RecoveredJobState,
}

#[async_trait]
pub trait JobRunner: Send + Sync {
    async fn provision(&self, spec: &RunSpec) -> Result<WorkspaceHandle>;
    async fn start(&self, handle: &WorkspaceHandle, launch: LaunchSpec) -> Result<RunningProcess>;
    async fn cancel(&self, job_id: Uuid) -> Result<()>;
    async fn reconcile(&self) -> Result<Vec<RecoveredJob>>;
    async fn cleanup(&self, handle: &WorkspaceHandle) -> Result<()>;

    /// Re-attaches log and exit monitoring to a job that is already running on a remote runner
    /// (for example, after a `burl-server` restart in Kubernetes mode).
    /// Returns `Ok(None)` when the runner does not support re-attaching.
    async fn attach_running(&self, _job_id: Uuid) -> Result<Option<RunningProcess>> {
        Ok(None)
    }

    /// Opens a runner-native interactive terminal for `job_id` (e.g. Kubernetes `pods/exec`).
    /// Returns `Ok(None)` when the runner uses local host PTY sessions instead.
    async fn open_terminal(
        &self,
        _job_id: Uuid,
        _cols: u16,
        _rows: u16,
    ) -> Result<Option<RemoteTerminal>> {
        Ok(None)
    }

    /// Opens an ephemeral interactive terminal inside a container/Pod with shared provider auth
    /// storage mounted at `/burl-auth` so users can complete CLI subscription logins from the UI.
    /// Returns `Ok(None)` when the runner uses local host PTY sessions instead.
    async fn open_auth_terminal(
        &self,
        _spec: AuthTerminalSpec,
    ) -> Result<Option<RemoteTerminal>> {
        Ok(None)
    }

    /// Executes a non-interactive command inside the remote job environment (e.g. Kubernetes
    /// `pods/exec`) to proxy workspace file browsing, editing, and git operations.
    /// Returns `Ok(None)` when the runner uses local filesystem access instead.
    async fn exec_command(
        &self,
        _job_id: Uuid,
        _cmd: Vec<String>,
        _stdin: Option<Vec<u8>>,
    ) -> Result<Option<ExecOutput>> {
        Ok(None)
    }

    /// Resolves the isolated TCP preview target host for a job's running dev servers.
    /// Defaults to loopback (`127.0.0.1` / `::1`) for local worktrees; Kubernetes runners
    /// resolve the authoritative Running Pod IP from the Kubernetes API.
    async fn preview_endpoint(&self, _job_id: Uuid) -> Result<PreviewEndpoint> {
        Ok(PreviewEndpoint::Loopback)
    }

    /// Returns the root OS PID for an active local job process group, if tracked.
    async fn active_pid(&self, _job_id: Uuid) -> Option<u32> {
        None
    }

    /// Spawns an ephemeral build/test container or Kubernetes Pod sharing the job's `/workspace`
    /// (e.g. `rust:1-bookworm`, `python:3.12-bookworm`, `gcc:14-bookworm`), runs a command,
    /// collects output + exit code, and removes the ephemeral container/Pod on completion.
    async fn run_ephemeral_container(
        &self,
        _spec: ContainerExecSpec,
    ) -> Result<ContainerExecResult> {
        Err(BurlError::InvalidState(
            "ephemeral build/test container execution is not supported by the active runner"
                .to_string(),
        ))
    }
}

/// Specification for spawning an ephemeral toolchain build/test Pod or container mounted on a job's `/workspace`.
#[derive(Debug, Clone)]
pub struct ContainerExecSpec {
    pub job_id: Uuid,
    pub exec_id: Uuid,
    pub image: String,
    pub command: String,
    /// Optional validated workspace-relative subdirectory (e.g. `backend`).
    pub workdir: Option<String>,
    /// Local workspace path (used by Docker/Podman container runner).
    pub workspace_path: PathBuf,
    pub env: HashMap<String, String>,
    pub timeout_secs: u64,
    pub cpu_limit: Option<String>,
    pub memory_limit: Option<String>,
}

/// Output captured from an ephemeral toolchain build/test container run.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContainerExecResult {
    pub image: String,
    pub exit_code: i32,
    pub output: String,
    pub timed_out: bool,
    pub duration_ms: u64,
}

/// Resolves friendly toolchain preset names (`rust`, `python`, `gcc`, `node`, `go`) or validates
/// an explicit OCI container image reference.
pub fn resolve_container_exec_image(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(BurlError::InvalidRequest(
            "container image or preset name cannot be empty (presets: rust, python, gcc, node, go)"
                .to_string(),
        ));
    }
    let resolved = match trimmed.to_ascii_lowercase().as_str() {
        "rust" | "cargo" => "rust:1-bookworm".to_string(),
        "python" | "python3" | "py" => "python:3.12-bookworm".to_string(),
        "gcc" | "c" | "cpp" | "c++" => "gcc:14-bookworm".to_string(),
        "node" | "nodejs" | "js" | "ts" => "node:22-bookworm".to_string(),
        "go" | "golang" => "golang:1.23-bookworm".to_string(),
        _ => {
            validate_container_image_ref(trimmed)?;
            trimmed.to_string()
        }
    };
    Ok(resolved)
}

/// Execution topology detected for rootless Podman (including Podman-ception inside containers).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PodmanRuntimeMode {
    /// Standard host Podman invocation.
    Host,
    /// Talking to a host Podman API socket mounted inside a container (`CONTAINER_HOST` or `podman.sock`).
    RemoteSocket {
        /// Explicit `--url` argument when `CONTAINER_HOST` env var is not already set.
        socket_url: Option<String>,
    },
    /// Nested rootless Podman running inside a container (Podman-in-Podman / Podman-ception).
    Nested {
        storage_driver: String,
        cgroups_disabled: bool,
        keep_id: bool,
    },
}

/// Detects whether Podman should run in `Host`, `RemoteSocket` (mounted host `podman.sock`),
/// or `Nested` (Podman-ception inside a containerized Burl environment) mode.
pub fn detect_podman_runtime_mode() -> PodmanRuntimeMode {
    let in_container =
        std::path::Path::new("/run/.containerenv").exists() || std::path::Path::new("/.dockerenv").exists();
    let force_nested = std::env::var("BURL_PODMAN_NESTED")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"));
    let container_host = std::env::var("CONTAINER_HOST")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let mounted_sock = ["/run/podman/podman.sock", "/var/run/podman/podman.sock"]
        .iter()
        .map(PathBuf::from)
        .chain(
            std::env::var_os("XDG_RUNTIME_DIR")
                .map(|d| PathBuf::from(d).join("podman/podman.sock")),
        )
        .find(|p| p.exists());
    let explicit_driver = std::env::var("BURL_PODMAN_STORAGE_DRIVER")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let has_fuse = std::path::Path::new("/dev/fuse").exists();
    let cgroups_writable = std::fs::read_to_string("/sys/fs/cgroup/cgroup.controllers")
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);
    let nested_keep_id = std::env::var("BURL_PODMAN_NESTED_KEEP_ID")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"));

    detect_podman_runtime_mode_with(
        in_container,
        force_nested,
        container_host.as_deref(),
        mounted_sock.as_deref(),
        explicit_driver.as_deref(),
        has_fuse,
        cgroups_writable,
        nested_keep_id,
    )
}

#[allow(clippy::too_many_arguments)]
fn detect_podman_runtime_mode_with(
    in_container: bool,
    force_nested: bool,
    container_host: Option<&str>,
    mounted_sock: Option<&std::path::Path>,
    explicit_driver: Option<&str>,
    has_fuse: bool,
    cgroups_writable: bool,
    nested_keep_id: bool,
) -> PodmanRuntimeMode {
    if !force_nested {
        if container_host.is_some() {
            return PodmanRuntimeMode::RemoteSocket { socket_url: None };
        }
        if in_container {
            if let Some(sock) = mounted_sock {
                return PodmanRuntimeMode::RemoteSocket {
                    socket_url: Some(format!("unix://{}", sock.display())),
                };
            }
        }
    }
    if force_nested || in_container {
        let storage_driver = explicit_driver
            .map(ToString::to_string)
            .unwrap_or_else(|| if has_fuse { "overlay" } else { "vfs" }.to_string());
        return PodmanRuntimeMode::Nested {
            storage_driver,
            cgroups_disabled: !cgroups_writable,
            keep_id: nested_keep_id,
        };
    }
    PodmanRuntimeMode::Host
}

/// Global Podman CLI arguments that must be placed BEFORE subcommands (`run`, `ps`, `rm`, `inspect`).
pub fn podman_global_args(mode: &PodmanRuntimeMode) -> Vec<String> {
    match mode {
        PodmanRuntimeMode::Host => Vec::new(),
        PodmanRuntimeMode::RemoteSocket { socket_url } => match socket_url {
            Some(url) => vec!["--remote".to_string(), "--url".to_string(), url.clone()],
            None => vec!["--remote".to_string()],
        },
        PodmanRuntimeMode::Nested { storage_driver, .. } => vec![
            "--cgroup-manager=cgroupfs".to_string(),
            "--events-backend=file".to_string(),
            format!("--storage-driver={storage_driver}"),
        ],
    }
}

/// Translates a container-local path (e.g. `/data/worktrees/job-1`) to its corresponding host path
/// when `burl` itself runs inside a Docker or Podman container and spawns sibling containers via
/// a mounted host socket. Controlled by `BURL_PODMAN_HOST_DATA_DIR` / `BURL_DOCKER_HOST_DATA_DIR`
/// (paired with `BURL_DATA_DIR`, default `/data`) and `BURL_PODMAN_HOST_WORKSPACE_DIR` /
/// `BURL_DOCKER_HOST_WORKSPACE_DIR` (paired with `/workspace`). Returns `path` unchanged on hosts.
pub fn resolve_container_host_path(path: &std::path::Path) -> PathBuf {
    let data_dir = std::env::var("BURL_DATA_DIR")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/data".to_string());
    let host_data = std::env::var("BURL_PODMAN_HOST_DATA_DIR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| std::env::var("BURL_DOCKER_HOST_DATA_DIR").ok());
    let host_ws = std::env::var("BURL_PODMAN_HOST_WORKSPACE_DIR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| std::env::var("BURL_DOCKER_HOST_WORKSPACE_DIR").ok());
    resolve_docker_host_path_with(path, &data_dir, host_data.as_deref(), host_ws.as_deref())
}

/// Backwards-compatible alias for [`resolve_container_host_path`].
pub fn resolve_docker_host_path(path: &std::path::Path) -> PathBuf {
    resolve_container_host_path(path)
}

fn resolve_docker_host_path_with(
    path: &std::path::Path,
    data_dir: &str,
    host_data: Option<&str>,
    host_ws: Option<&str>,
) -> PathBuf {
    if let Some(host_data) = host_data.map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(rel) = path.strip_prefix(data_dir) {
            return PathBuf::from(host_data).join(rel);
        }
    }
    if let Some(host_ws) = host_ws.map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(rel) = path.strip_prefix("/workspace") {
            return PathBuf::from(host_ws).join(rel);
        }
    }
    path.to_path_buf()
}

/// Network target resolved by a `JobRunner` for authenticated live app preview proxying.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreviewEndpoint {
    /// Local host loopback (`127.0.0.1` / `::1`).
    Loopback,
    /// Isolated remote container/Pod IP address (e.g. Kubernetes Pod IP).
    PodIp(IpAddr),
}

/// A listening TCP port detected for a job's running processes or container/Pod.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DetectedPort {
    pub port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    /// Origin of detection: `"job_process"`, `"terminal_pty"`, `"pod"`, or `"localhost"`.
    pub source: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_container_exec_presets_and_validates_custom_images() {
        assert_eq!(resolve_container_exec_image("rust").unwrap(), "rust:1-bookworm");
        assert_eq!(
            resolve_container_exec_image("python").unwrap(),
            "python:3.12-bookworm"
        );
        assert_eq!(resolve_container_exec_image("gcc").unwrap(), "gcc:14-bookworm");
        assert_eq!(resolve_container_exec_image("node").unwrap(), "node:22-bookworm");
        assert_eq!(
            resolve_container_exec_image("go").unwrap(),
            "golang:1.23-bookworm"
        );
        assert_eq!(
            resolve_container_exec_image("ctr.int.techboredom.com:8443/custom/rust:1.85").unwrap(),
            "ctr.int.techboredom.com:8443/custom/rust:1.85"
        );
        assert!(resolve_container_exec_image("").is_err());
        assert!(resolve_container_exec_image("--privileged").is_err());
        assert!(resolve_container_exec_image("rust; rm -rf /").is_err());
    }

    #[test]
    fn translates_container_paths_to_docker_host_paths() {
        use std::path::Path;

        assert_eq!(
            resolve_docker_host_path_with(
                Path::new("/data/worktrees/job-123"),
                "/data",
                Some("/srv/burl-data"),
                Some("/srv/repo"),
            ),
            PathBuf::from("/srv/burl-data/worktrees/job-123")
        );
        assert_eq!(
            resolve_docker_host_path_with(
                Path::new("/workspace"),
                "/data",
                Some("/srv/burl-data"),
                Some("/srv/repo"),
            ),
            PathBuf::from("/srv/repo")
        );
        assert_eq!(
            resolve_docker_host_path_with(
                Path::new("/workspace/sub"),
                "/data",
                None,
                Some("/srv/repo"),
            ),
            PathBuf::from("/srv/repo/sub")
        );
        assert_eq!(
            resolve_docker_host_path_with(Path::new("/home/alice/repo"), "/data", None, None),
            PathBuf::from("/home/alice/repo")
        );
    }

    #[test]
    fn detects_podman_host_remote_socket_and_nested_modes() {
        use std::path::Path;

        // 1. Bare host -> Host mode
        assert_eq!(
            detect_podman_runtime_mode_with(false, false, None, None, None, false, true, false),
            PodmanRuntimeMode::Host
        );
        assert!(podman_global_args(&PodmanRuntimeMode::Host).is_empty());

        // 2. Inside container with mounted host podman.sock -> RemoteSocket
        let remote = detect_podman_runtime_mode_with(
            true,
            false,
            None,
            Some(Path::new("/run/podman/podman.sock")),
            None,
            false,
            false,
            false,
        );
        assert_eq!(
            remote,
            PodmanRuntimeMode::RemoteSocket {
                socket_url: Some("unix:///run/podman/podman.sock".to_string()),
            }
        );
        assert_eq!(
            podman_global_args(&remote),
            vec!["--remote", "--url", "unix:///run/podman/podman.sock"]
        );

        // 3. Inside container with no socket -> Nested Podman-ception (vfs without /dev/fuse, overlay with /dev/fuse)
        let nested_vfs = detect_podman_runtime_mode_with(
            true, false, None, None, None, false, false, false,
        );
        assert_eq!(
            nested_vfs,
            PodmanRuntimeMode::Nested {
                storage_driver: "vfs".to_string(),
                cgroups_disabled: true,
                keep_id: false,
            }
        );
        assert_eq!(
            podman_global_args(&nested_vfs),
            vec![
                "--cgroup-manager=cgroupfs",
                "--events-backend=file",
                "--storage-driver=vfs",
            ]
        );

        let nested_fuse = detect_podman_runtime_mode_with(
            true, true, Some("unix:///ignored"), None, None, true, true, true,
        );
        assert_eq!(
            nested_fuse,
            PodmanRuntimeMode::Nested {
                storage_driver: "overlay".to_string(),
                cgroups_disabled: false,
                keep_id: true,
            }
        );
    }
}
