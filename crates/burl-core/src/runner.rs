use crate::error::Result;
use crate::event::OutputStream;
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
}

#[derive(Debug, Clone)]
pub struct WorkspaceHandle {
    pub job_id: Uuid,
    pub path: PathBuf,
    pub repo_root: Option<PathBuf>,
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

#[derive(Debug, Clone)]
pub struct RecoveredJob {
    pub job_id: Uuid,
    pub still_running: bool,
}

#[async_trait]
pub trait JobRunner: Send + Sync {
    async fn provision(&self, spec: &RunSpec) -> Result<WorkspaceHandle>;
    async fn start(&self, handle: &WorkspaceHandle, launch: LaunchSpec) -> Result<RunningProcess>;
    async fn cancel(&self, job_id: Uuid) -> Result<()>;
    async fn reconcile(&self) -> Result<Vec<RecoveredJob>>;
    async fn cleanup(&self, handle: &WorkspaceHandle) -> Result<()>;
}
