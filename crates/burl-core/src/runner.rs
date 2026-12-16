use crate::error::Result;
use crate::event::OutputStream;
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
