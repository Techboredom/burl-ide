use async_trait::async_trait;
use burl_core::{
    validate_git_ref_name, BurlError, JobRunner, LaunchSpec, OutputChunk, OutputStream,
    RecoveredJob, Result, RunSpec, RunningProcess, WorkspaceHandle, CONTROL_PLANE_SECRET_ENVS,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot, Mutex};
use tracing::{debug, warn};
use uuid::Uuid;

#[cfg(unix)]
use std::os::unix::process::CommandExt;

struct ActiveProcess {
    pid: u32,
}

pub struct LocalWorktreeRunner {
    worktrees_dir: PathBuf,
    active: Arc<Mutex<HashMap<Uuid, ActiveProcess>>>,
}

fn is_forbidden_system_path(path: &Path) -> bool {
    if path.parent().is_none() {
        return true;
    }
    let s = path.to_string_lossy();
    matches!(
        s.as_ref(),
        "/etc"
            | "/private/etc"
            | "/System"
            | "/proc"
            | "/sys"
            | "/dev"
            | "/boot"
            | "/sbin"
            | "/usr/sbin"
    )
}

impl LocalWorktreeRunner {
    pub fn new(worktrees_dir: PathBuf) -> Result<Self> {
        std::fs::create_dir_all(&worktrees_dir)?;
        Ok(Self {
            worktrees_dir,
            active: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    async fn detect_git_repo(path: &Path) -> Option<PathBuf> {
        let out = Command::new("git")
            .arg("-C")
            .arg(path)
            .args(["rev-parse", "--show-toplevel"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
            .await
            .ok()?;

        if !out.status.success() {
            return None;
        }
        let root = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if root.is_empty() {
            None
        } else {
            Some(PathBuf::from(root))
        }
    }

    async fn git_has_head_commit(repo_root: &Path) -> bool {
        Command::new("git")
            .arg("-C")
            .arg(repo_root)
            .args(["rev-parse", "--verify", "HEAD"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await
            .map(|s| s.success())
            .unwrap_or(false)
    }
}

#[async_trait]
impl JobRunner for LocalWorktreeRunner {
    async fn provision(&self, spec: &RunSpec) -> Result<WorkspaceHandle> {
        if !spec.repo_path.exists() {
            return Err(BurlError::Runner(format!(
                "repository path does not exist: {}",
                spec.repo_path.display()
            )));
        }

        let canonical = std::fs::canonicalize(&spec.repo_path).unwrap_or(spec.repo_path.clone());
        if is_forbidden_system_path(&canonical) {
            return Err(BurlError::InvalidRequest(format!(
                "refusing to use protected system directory as workspace: {}",
                canonical.display()
            )));
        }

        let Some(repo_root) = Self::detect_git_repo(&canonical).await else {
            return Ok(WorkspaceHandle {
                job_id: spec.job_id,
                path: canonical,
                repo_root: None,
                branch: None,
                is_worktree: false,
                note: Some(
                    "Target directory is not a git repository; running directly in directory."
                        .to_string(),
                ),
            });
        };

        if !Self::git_has_head_commit(&repo_root).await {
            return Ok(WorkspaceHandle {
                job_id: spec.job_id,
                path: repo_root.clone(),
                repo_root: Some(repo_root),
                branch: None,
                is_worktree: false,
                note: Some(
                    "Git repository has no commits yet; running directly in repo directory."
                        .to_string(),
                ),
            });
        }

        let short_id = &spec.job_id.to_string()[..8];
        let branch = format!("burl/{short_id}");
        let worktree_path = self.worktrees_dir.join(spec.job_id.to_string());
        let base_ref = spec
            .base_branch
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("HEAD");
        validate_git_ref_name(base_ref)?;

        let out = Command::new("git")
            .arg("-C")
            .arg(&repo_root)
            .args(["worktree", "add", "-b", &branch, "--"])
            .arg(&worktree_path)
            .arg(base_ref)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .await?;

        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(BurlError::Runner(format!(
                "failed to create git worktree from '{base_ref}': {stderr}"
            )));
        }

        debug!(
            job_id = %spec.job_id,
            worktree = %worktree_path.display(),
            branch = %branch,
            "provisioned isolated git worktree"
        );

        let note =
            format!("Isolated git worktree checked out on branch '{branch}' from '{base_ref}'.");

        Ok(WorkspaceHandle {
            job_id: spec.job_id,
            path: worktree_path,
            repo_root: Some(repo_root),
            branch: Some(branch),
            is_worktree: true,
            note: Some(note),
        })
    }

    async fn start(&self, handle: &WorkspaceHandle, launch: LaunchSpec) -> Result<RunningProcess> {
        let mut std_cmd = std::process::Command::new(&launch.program);
        for secret_key in CONTROL_PLANE_SECRET_ENVS {
            std_cmd.env_remove(secret_key);
        }
        std_cmd
            .args(&launch.args)
            .current_dir(&launch.cwd)
            .envs(&launch.env)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        #[cfg(unix)]
        {
            std_cmd.process_group(0);
        }

        let mut cmd = Command::from(std_cmd);
        let mut child = cmd
            .spawn()
            .map_err(|e| BurlError::Runner(format!("failed to spawn '{}': {e}", launch.program)))?;

        let pid = child
            .id()
            .ok_or_else(|| BurlError::Runner("spawned process did not return a PID".to_string()))?;

        {
            let mut active = self.active.lock().await;
            active.insert(handle.job_id, ActiveProcess { pid });
        }

        let stdout = child.stdout.take();
        let stderr = child.stderr.take();

        let (output_tx, output_rx) = mpsc::channel::<OutputChunk>(512);
        let (exit_tx, exit_rx) = oneshot::channel::<Result<Option<i32>>>();

        let stdout_task = stdout.map(|out| {
            let tx = output_tx.clone();
            tokio::spawn(async move {
                let mut reader = BufReader::new(out).lines();
                while let Ok(Some(line)) = reader.next_line().await {
                    if tx
                        .send(OutputChunk {
                            stream: OutputStream::Stdout,
                            line,
                        })
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            })
        });

        let stderr_task = stderr.map(|err| {
            let tx = output_tx.clone();
            tokio::spawn(async move {
                let mut reader = BufReader::new(err).lines();
                while let Ok(Some(line)) = reader.next_line().await {
                    if tx
                        .send(OutputChunk {
                            stream: OutputStream::Stderr,
                            line,
                        })
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            })
        });
        drop(output_tx);

        let active_ref = Arc::clone(&self.active);
        let job_id = handle.job_id;
        tokio::spawn(async move {
            let wait_res = child.wait().await;
            if let Some(t) = stdout_task {
                let _ = t.await;
            }
            if let Some(t) = stderr_task {
                let _ = t.await;
            }
            {
                let mut active = active_ref.lock().await;
                active.remove(&job_id);
            }
            let exit = match wait_res {
                Ok(status) => Ok(status.code()),
                Err(e) => Err(BurlError::Io(e)),
            };
            let _ = exit_tx.send(exit);
        });

        Ok(RunningProcess { output_rx, exit_rx })
    }

    async fn cancel(&self, job_id: Uuid) -> Result<()> {
        let pid = {
            let active = self.active.lock().await;
            active.get(&job_id).map(|p| p.pid)
        };

        let Some(pid) = pid else {
            return Ok(());
        };

        #[cfg(unix)]
        {
            // Signal the entire process group (negative PID)
            let pgid = format!("-{pid}");
            let _ = Command::new("/bin/kill")
                .args(["-TERM", &pgid])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .await;

            let active_ref = Arc::clone(&self.active);
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                let still_running = active_ref.lock().await.contains_key(&job_id);
                if still_running {
                    let _ = Command::new("/bin/kill")
                        .args(["-KILL", &pgid])
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status()
                        .await;
                }
            });
        }

        #[cfg(not(unix))]
        {
            warn!(job_id = %job_id, pid = pid, "cancel not implemented for non-unix host");
        }

        Ok(())
    }

    async fn reconcile(&self) -> Result<Vec<RecoveredJob>> {
        // Local child processes do not survive a server process restart.
        Ok(Vec::new())
    }

    async fn cleanup(&self, handle: &WorkspaceHandle) -> Result<()> {
        if !handle.is_worktree {
            return Ok(());
        }

        if let Some(repo_root) = &handle.repo_root {
            let out = Command::new("git")
                .arg("-C")
                .arg(repo_root)
                .args(["worktree", "remove", "--force"])
                .arg(&handle.path)
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .output()
                .await?;

            if !out.status.success() {
                warn!(
                    job_id = %handle.job_id,
                    stderr = %String::from_utf8_lossy(&out.stderr),
                    "git worktree remove failed; attempting directory cleanup"
                );
                let _ = std::fs::remove_dir_all(&handle.path);
            }

            if let Some(branch) = &handle.branch {
                let _ = Command::new("git")
                    .arg("-C")
                    .arg(repo_root)
                    .args(["branch", "-D", branch])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .await;
            }
        }

        Ok(())
    }
}
