use async_trait::async_trait;
use burl_core::{
    is_blocked_child_env, is_control_plane_secret_env, scrub_std_command_env, validate_env_key,
    validate_git_ref_name, BurlError, JobRunner, LaunchSpec, OutputChunk, OutputStream,
    RecoveredJob, Result, RunSpec, RunningProcess, WorkspaceHandle, CONTROL_PLANE_SECRET_ENVS,
};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot, Mutex};
use tracing::{debug, info, warn};
use uuid::Uuid;

#[cfg(unix)]
use std::os::unix::process::CommandExt;

pub struct LocalWorktreeRunner {
    worktrees_dir: PathBuf,
    active: Arc<Mutex<HashMap<Uuid, u32>>>,
}

fn spawn_line_reader<R: AsyncRead + Unpin + Send + 'static>(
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

fn sanitized_git() -> Command {
    let mut cmd = Command::new("git");
    for secret_key in CONTROL_PLANE_SECRET_ENVS {
        cmd.env_remove(secret_key);
    }
    for (k, _) in std::env::vars_os() {
        if is_control_plane_secret_env(&k.to_string_lossy()) {
            cmd.env_remove(&k);
        }
    }
    cmd.kill_on_drop(true);
    cmd
}

fn is_forbidden_system_path(path: &Path) -> bool {
    if path.parent().is_none() {
        return true;
    }
    const FORBIDDEN_PREFIXES: &[&str] = &[
        "/etc",
        "/private/etc",
        "/System",
        "/proc",
        "/sys",
        "/dev",
        "/boot",
        "/root",
        "/usr",
        "/bin",
        "/sbin",
        "/lib",
        "/lib64",
        "/var/run",
        "/run",
    ];
    FORBIDDEN_PREFIXES
        .iter()
        .any(|prefix| path.starts_with(Path::new(prefix)))
}

impl LocalWorktreeRunner {
    pub fn new(worktrees_dir: PathBuf) -> Result<Self> {
        std::fs::create_dir_all(&worktrees_dir)?;
        Ok(Self {
            worktrees_dir,
            active: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    /// Removes orphaned UUID worktree directories under `worktrees_dir` that do not belong to any
    /// known job in the store and are not actively running. Also runs `git worktree prune` on any
    /// parent repositories discovered from those worktrees.
    pub async fn gc_orphaned_worktrees(&self, known_job_ids: &HashSet<Uuid>) -> usize {
        let mut entries = match tokio::fs::read_dir(&self.worktrees_dir).await {
            Ok(rd) => rd,
            Err(e) => {
                warn!(
                    dir = %self.worktrees_dir.display(),
                    error = %e,
                    "failed to read worktrees directory during GC"
                );
                return 0;
            }
        };

        let active_ids: HashSet<Uuid> = {
            let active = self.active.lock().await;
            active.keys().copied().collect()
        };

        let mut removed = 0usize;
        let mut repos_to_prune: HashSet<PathBuf> = HashSet::new();

        while let Ok(Some(entry)) = entries.next_entry().await {
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            let Ok(job_id) = Uuid::parse_str(name_str) else {
                continue;
            };
            if known_job_ids.contains(&job_id) || active_ids.contains(&job_id) {
                continue;
            }

            let path = entry.path();
            if !path.is_dir() {
                continue;
            }

            // Try to discover parent repo git-common-dir so we can prune stale worktree metadata.
            if let Some(common_git_dir) = Self::detect_git_common_dir(&path).await {
                if let Some(parent) = common_git_dir.parent() {
                    repos_to_prune.insert(parent.to_path_buf());
                }
            }

            match tokio::fs::remove_dir_all(&path).await {
                Ok(()) => {
                    removed += 1;
                    info!(
                        job_id = %job_id,
                        path = %path.display(),
                        "pruned orphaned worktree directory"
                    );
                }
                Err(e) => {
                    warn!(
                        job_id = %job_id,
                        path = %path.display(),
                        error = %e,
                        "failed to remove orphaned worktree directory"
                    );
                }
            }
        }

        for repo_root in repos_to_prune {
            let _ = sanitized_git()
                .arg("-C")
                .arg(&repo_root)
                .args(["worktree", "prune"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .await;
        }

        removed
    }

    async fn detect_git_common_dir(path: &Path) -> Option<PathBuf> {
        let out = sanitized_git()
            .arg("-C")
            .arg(path)
            .args(["rev-parse", "--git-common-dir"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
            .await
            .ok()?;

        if !out.status.success() {
            return None;
        }
        let dir = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if dir.is_empty() {
            return None;
        }
        let p = PathBuf::from(&dir);
        if p.is_absolute() {
            Some(p)
        } else {
            Some(path.join(p))
        }
    }

    async fn detect_git_repo(path: &Path) -> Option<PathBuf> {
        let out = sanitized_git()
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
        sanitized_git()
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
                base_branch: spec.base_branch.clone(),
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
                base_branch: spec.base_branch.clone(),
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

        let out = sanitized_git()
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
            base_branch: spec.base_branch.clone(),
            branch: Some(branch),
            is_worktree: true,
            note: Some(note),
        })
    }

    async fn start(&self, handle: &WorkspaceHandle, launch: LaunchSpec) -> Result<RunningProcess> {
        let mut std_cmd = std::process::Command::new(&launch.program);
        scrub_std_command_env(&mut std_cmd);
        for (k, v) in &launch.env {
            if validate_env_key(k).is_ok() && !is_blocked_child_env(k) && !v.contains('\0') {
                std_cmd.env(k, v);
            }
        }
        std_cmd
            .args(&launch.args)
            .current_dir(&launch.cwd)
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
            active.insert(handle.job_id, pid);
        }

        let stdout = child.stdout.take();
        let stderr = child.stderr.take();

        let (output_tx, output_rx) = mpsc::channel::<OutputChunk>(512);
        let (exit_tx, exit_rx) = oneshot::channel::<Result<Option<i32>>>();

        let stdout_task = stdout
            .map(|out| spawn_line_reader(out, OutputStream::Stdout, output_tx.clone()));
        let stderr_task = stderr
            .map(|err| spawn_line_reader(err, OutputStream::Stderr, output_tx.clone()));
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
            active.get(&job_id).copied()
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
            let out = sanitized_git()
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
                let path_to_remove = handle.path.clone();
                let _ = tokio::task::spawn_blocking(move || std::fs::remove_dir_all(path_to_remove)).await;
            }

            if let Some(branch) = &handle.branch {
                let _ = sanitized_git()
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

    async fn active_pid(&self, job_id: Uuid) -> Option<u32> {
        self.active.lock().await.get(&job_id).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn gc_orphaned_worktrees_removes_only_unknown_uuid_dirs() {
        let base = std::env::temp_dir().join(format!("burl-wt-gc-{}", Uuid::new_v4()));
        let runner = LocalWorktreeRunner::new(base.clone()).expect("runner init");

        let known_id = Uuid::new_v4();
        let orphan_id = Uuid::new_v4();
        let known_dir = base.join(known_id.to_string());
        let orphan_dir = base.join(orphan_id.to_string());
        let non_uuid_dir = base.join("keep-me");

        std::fs::create_dir_all(&known_dir).unwrap();
        std::fs::create_dir_all(&orphan_dir).unwrap();
        std::fs::create_dir_all(&non_uuid_dir).unwrap();

        let mut known = HashSet::new();
        known.insert(known_id);

        let pruned = runner.gc_orphaned_worktrees(&known).await;
        assert_eq!(pruned, 1);
        assert!(known_dir.exists());
        assert!(!orphan_dir.exists());
        assert!(non_uuid_dir.exists());

        let _ = std::fs::remove_dir_all(&base);
    }
}
