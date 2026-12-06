use crate::error::Result;
use crate::event::OutputStream;
use crate::pipeline::StepResources;
use async_trait::async_trait;
use std::collections::HashMap;
use std::path::PathBuf;
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct RunSpec {
    pub job_id: Uuid,
    pub repo_path: PathBuf,
    pub base_branch: Option<String>,
    /// Optional container image override (used by K8sPodRunner for per-step pipeline images).
    pub container_image: Option<String>,
    /// Optional CPU/memory resource overrides (used by K8sPodRunner for per-step pipeline sizing).
    pub resources: Option<StepResources>,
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
    pub still_running: bool,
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
}
