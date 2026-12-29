mod sandbox;
pub use sandbox::{
    LocalSandboxConfig, LocalSandboxLimits, LocalSandboxMode, ResolvedLocalSandbox,
};

use async_trait::async_trait;
use burl_core::{
    detect_podman_runtime_mode, is_allowed_launch_env, is_blocked_child_env,
    is_control_plane_secret_env, normalize_lexical_rel_path, podman_global_args,
    resolve_container_host_path, scrub_std_command_env, validate_container_image_ref,
    validate_env_key, validate_git_ref_name, BurlError, ContainerExecResult, ContainerExecSpec,
    JobRunner, LaunchSpec, OutputChunk, OutputStream, PodmanRuntimeMode, RecoveredJob, Result,
    RunSpec, RunningProcess, WorkspaceHandle, CONTROL_PLANE_SECRET_ENVS,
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
    sandbox: ResolvedLocalSandbox,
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
        Self::with_sandbox(worktrees_dir, LocalSandboxConfig::default())
    }

    pub fn with_sandbox(worktrees_dir: PathBuf, sandbox_cfg: LocalSandboxConfig) -> Result<Self> {
        std::fs::create_dir_all(&worktrees_dir)?;
        let sandbox = ResolvedLocalSandbox::resolve(&sandbox_cfg)?;
        Ok(Self {
            worktrees_dir,
            active: Arc::new(Mutex::new(HashMap::new())),
            sandbox,
        })
    }

    pub fn sandbox_active(&self) -> bool {
        self.sandbox.is_active()
    }

    pub fn sandbox_kind(&self) -> &'static str {
        self.sandbox.kind_name()
    }

    pub fn ephemeral_home(&self) -> bool {
        self.sandbox.ephemeral_home()
    }

    fn sandbox_home_dir(&self, job_id: Uuid) -> PathBuf {
        self.worktrees_dir
            .join(".sandbox-homes")
            .join(job_id.to_string())
    }

    fn resolve_sandbox_home_for_launch(&self, job_id: Uuid, launch: &LaunchSpec) -> Result<PathBuf> {
        if !self.sandbox.ephemeral_home() {
            if let Some(raw_home) = launch
                .env
                .get("BURL_USER_HOME_DIR")
                .map(String::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let p = PathBuf::from(raw_home);
                if p.is_absolute() {
                    burl_core::ensure_private_dir(&p)?;
                    return Ok(p);
                }
            }
        }
        let home_dir = self.sandbox_home_dir(job_id);
        burl_core::ensure_private_dir(&home_dir)?;
        Ok(home_dir)
    }

    /// Wraps a command in the configured local namespace sandbox (e.g. `bwrap`) if active.
    pub fn wrap_command_for_job(
        &self,
        handle: &WorkspaceHandle,
        launch: &LaunchSpec,
        interactive_pty: bool,
    ) -> Result<Option<(String, Vec<String>)>> {
        if !self.sandbox.is_active() {
            return Ok(None);
        }
        let home_dir = self.resolve_sandbox_home_for_launch(handle.job_id, launch)?;
        Ok(self
            .sandbox
            .wrap_launch(handle, launch, &home_dir, interactive_pty))
    }

    /// Wraps an arbitrary workspace-scoped command (LSP server, ACP agent, interactive shell)
    /// inside `bwrap` with access ONLY to `workspace_dir` and `user_home_dir`.
    pub fn wrap_workspace_command(
        &self,
        workspace_dir: &Path,
        user_home_dir: &Path,
        launch: &LaunchSpec,
        interactive_pty: bool,
    ) -> Result<Option<(String, Vec<String>)>> {
        if !self.sandbox.is_active() {
            return Ok(None);
        }
        burl_core::ensure_private_dir(user_home_dir)?;
        Ok(self
            .sandbox
            .wrap_workspace_command(workspace_dir, user_home_dir, launch, interactive_pty))
    }

    /// Wraps a home-only command (such as an interactive CLI provider login PTY) inside `bwrap`
    /// mounting ONLY `user_home_dir` at `/home/burl`.
    pub fn wrap_home_only_command(
        &self,
        user_home_dir: &Path,
        program: &str,
        args: &[String],
        interactive_pty: bool,
    ) -> Result<Option<(String, Vec<String>)>> {
        if !self.sandbox.is_active() {
            return Ok(None);
        }
        burl_core::ensure_private_dir(user_home_dir)?;
        Ok(self
            .sandbox
            .wrap_home_only_command(user_home_dir, program, args, interactive_pty))
    }

    /// Detects an available container CLI (`BURL_CONTAINER_BIN`, `docker`, or `podman`) on PATH.
    /// For `docker`, verifies either `DOCKER_HOST` is set or `/var/run/docker.sock` exists.
    pub fn detect_container_cli() -> Option<String> {
        if let Ok(explicit) = std::env::var("BURL_CONTAINER_BIN") {
            let trimmed = explicit.trim();
            if !trimmed.is_empty() && find_in_path(trimmed) {
                return Some(trimmed.to_string());
            }
        }
        let docker_sock_ready = std::env::var("DOCKER_HOST")
            .map(|v| !v.trim().is_empty())
            .unwrap_or(false)
            || Path::new("/var/run/docker.sock").exists()
            || std::env::var_os("XDG_RUNTIME_DIR")
                .map(|d| PathBuf::from(d).join("docker.sock").exists())
                .unwrap_or(false)
            || std::env::var_os("HOME")
                .map(|h| PathBuf::from(h).join(".docker/run/docker.sock").exists())
                .unwrap_or(false);
        if find_in_path("docker") && docker_sock_ready {
            return Some("docker".to_string());
        }
        let podman_remote_ready = std::env::var("CONTAINER_HOST")
            .map(|v| !v.trim().is_empty())
            .unwrap_or(false)
            || Path::new("/run/podman/podman.sock").exists()
            || Path::new("/var/run/podman/podman.sock").exists()
            || std::env::var_os("XDG_RUNTIME_DIR")
                .map(|d| PathBuf::from(d).join("podman/podman.sock").exists())
                .unwrap_or(false);
        if find_in_path("podman") {
            return Some("podman".to_string());
        }
        if find_in_path("podman-remote") && podman_remote_ready {
            return Some("podman-remote".to_string());
        }
        None
    }

    pub fn container_cli_available(&self) -> bool {
        Self::detect_container_cli().is_some()
    }

    /// Removes orphaned UUID worktree directories under `worktrees_dir` that do not belong to any
    /// known job in the store and are not actively running. Also runs `git worktree prune` on any
    /// parent repositories discovered from those worktrees.
    pub async fn gc_orphaned_worktrees(&self, known_job_ids: &HashSet<Uuid>) -> usize {
        let active_ids: HashSet<Uuid> = {
            let active = self.active.lock().await;
            active.keys().copied().collect()
        };

        // Sweep legacy flat UUIDs, shared/, and users/<uid>/ directories under worktrees_dir.
        let mut parent_dirs: Vec<PathBuf> = vec![
            self.worktrees_dir.clone(),
            self.worktrees_dir.join("shared"),
        ];
        let users_root = self.worktrees_dir.join("users");
        if let Ok(mut rd) = tokio::fs::read_dir(&users_root).await {
            while let Ok(Some(entry)) = rd.next_entry().await {
                if entry.path().is_dir() {
                    parent_dirs.push(entry.path());
                }
            }
        }

        let mut removed = 0usize;
        let mut repos_to_prune: HashSet<PathBuf> = HashSet::new();

        for scan_dir in parent_dirs {
            let mut entries = match tokio::fs::read_dir(&scan_dir).await {
                Ok(rd) => rd,
                Err(_) => continue,
            };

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
                if path.join(".git").is_file() {
                    if let Some(common_git_dir) = Self::detect_git_common_dir(&path).await {
                        if let Some(parent) = common_git_dir.parent() {
                            repos_to_prune.insert(parent.to_path_buf());
                        }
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

        // Also prune orphaned per-job sandbox home directories.
        let homes_root = self.worktrees_dir.join(".sandbox-homes");
        if let Ok(mut rd) = tokio::fs::read_dir(&homes_root).await {
            while let Ok(Some(entry)) = rd.next_entry().await {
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
                let _ = tokio::fs::remove_dir_all(entry.path()).await;
            }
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
        let owner_dir = match spec.owner_user_id {
            Some(uid) => {
                let d = self.worktrees_dir.join("users").join(uid.to_string());
                burl_core::ensure_private_dir(&d)?;
                d
            }
            None => {
                let d = self.worktrees_dir.join("shared");
                std::fs::create_dir_all(&d)?;
                d
            }
        };
        let worktree_path = owner_dir.join(spec.job_id.to_string());
        let base_ref = spec
            .base_branch
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(b) = base_ref {
            validate_git_ref_name(b)?;
        }

        // When sandboxing is active (or standalone isolation is explicitly requested),
        // create a self-contained `--no-hardlinks` git clone instead of a shared git worktree
        // so `bwrap` NEVER mounts the parent repository's `.git` directory across jobs/users.
        if spec.isolated_clone || self.sandbox.is_active() {
            if worktree_path.exists() {
                let _ = tokio::fs::remove_dir_all(&worktree_path).await;
            }
            let mut clone_cmd = sanitized_git();
            clone_cmd.args(["-c", "protocol.file.allow=always", "clone", "--no-hardlinks"]);
            if let Some(base) = base_ref {
                clone_cmd.args(["--branch", base]);
            }
            clone_cmd
                .arg("--")
                .arg(&repo_root)
                .arg(&worktree_path)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());

            let out = clone_cmd.output().await?;
            if !out.status.success() {
                let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                let _ = tokio::fs::remove_dir_all(&worktree_path).await;
                return Err(BurlError::Runner(format!(
                    "failed to create isolated git clone: {stderr}"
                )));
            }

            let co = sanitized_git()
                .arg("-C")
                .arg(&worktree_path)
                .args(["checkout", "-B", &branch])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .output()
                .await?;
            if !co.status.success() {
                let stderr = String::from_utf8_lossy(&co.stderr).trim().to_string();
                let _ = tokio::fs::remove_dir_all(&worktree_path).await;
                return Err(BurlError::Runner(format!(
                    "failed to checkout isolated branch '{branch}': {stderr}"
                )));
            }

            // Preserve upstream `origin` URL rather than leaking the local host repo path.
            if let Ok(origin_out) = sanitized_git()
                .arg("-C")
                .arg(&repo_root)
                .args(["remote", "get-url", "origin"])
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
                        let _ = sanitized_git()
                            .arg("-C")
                            .arg(&worktree_path)
                            .args(["remote", "set-url", "origin", "--", &upstream])
                            .stdout(Stdio::null())
                            .stderr(Stdio::null())
                            .status()
                            .await;
                    }
                }
            }

            let base_label = base_ref.unwrap_or("HEAD");
            debug!(
                job_id = %spec.job_id,
                workspace = %worktree_path.display(),
                branch = %branch,
                "provisioned standalone isolated git clone"
            );

            return Ok(WorkspaceHandle {
                job_id: spec.job_id,
                path: worktree_path,
                repo_root: Some(repo_root),
                base_branch: spec.base_branch.clone(),
                branch: Some(branch.clone()),
                is_worktree: false,
                note: Some(format!(
                    "Standalone isolated git clone checked out on branch '{branch}' from '{base_label}'."
                )),
            });
        }

        let base_ref_str = base_ref.unwrap_or("HEAD");
        let out = sanitized_git()
            .arg("-C")
            .arg(&repo_root)
            .args(["worktree", "add", "-b", &branch, "--"])
            .arg(&worktree_path)
            .arg(base_ref_str)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .await?;

        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(BurlError::Runner(format!(
                "failed to create git worktree from '{base_ref_str}': {stderr}"
            )));
        }

        debug!(
            job_id = %spec.job_id,
            worktree = %worktree_path.display(),
            branch = %branch,
            "provisioned isolated git worktree"
        );

        let note =
            format!("Isolated git worktree checked out on branch '{branch}' from '{base_ref_str}'.");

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
        let mut std_cmd = if let Some((bwrap_bin, bwrap_args)) =
            self.wrap_command_for_job(handle, &launch, false)?
        {
            let mut cmd = std::process::Command::new(&bwrap_bin);
            cmd.args(&bwrap_args);
            cmd
        } else {
            let mut cmd = std::process::Command::new(&launch.program);
            cmd.args(&launch.args).current_dir(&launch.cwd);
            cmd
        };
        scrub_std_command_env(&mut std_cmd);
        for (k, v) in &launch.env {
            if k.eq_ignore_ascii_case("BURL_USER_HOME_DIR")
                || k.eq_ignore_ascii_case("BURL_USER_HOME_SUBPATH")
            {
                continue;
            }
            if is_allowed_launch_env(&launch.program, &launch.args, k) && !v.contains('\0') {
                std_cmd.env(k, v);
            }
        }
        std_cmd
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

        if let Some(pid) = pid {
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
        }

        // Also stop and remove any ephemeral build/test containers spawned for this job.
        if let Some(bin) = Self::detect_container_cli() {
            let is_podman = bin.contains("podman");
            let podman_prefix = if is_podman {
                podman_global_args(&detect_podman_runtime_mode())
            } else {
                Vec::new()
            };
            let label_filter = format!("label=burl.dev/parent-job-id={job_id}");
            let mut ps = Command::new(&bin);
            scrub_std_command_env(ps.as_std_mut());
            if let Ok(out) = ps
                .args(&podman_prefix)
                .args(["ps", "-aq", "--filter", &label_filter])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .output()
                .await
            {
                let ids: Vec<String> = String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .collect();
                if !ids.is_empty() {
                    let mut rm = Command::new(&bin);
                    scrub_std_command_env(rm.as_std_mut());
                    let _ = rm
                        .args(&podman_prefix)
                        .arg("rm")
                        .arg("-f")
                        .args(&ids)
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status()
                        .await;
                }
            }
        }

        Ok(())
    }

    async fn reconcile(&self) -> Result<Vec<RecoveredJob>> {
        // Local child processes do not survive a server process restart.
        Ok(Vec::new())
    }

    async fn cleanup(&self, handle: &WorkspaceHandle) -> Result<()> {
        let sandbox_home = self.sandbox_home_dir(handle.job_id);
        if sandbox_home.exists() {
            let _ = tokio::fs::remove_dir_all(&sandbox_home).await;
        }
        if !handle.is_worktree {
            // Standalone isolated clones created inside `worktrees_dir` must still be removed on cleanup.
            if let (Ok(canon_root), Ok(canon_ws)) = (
                std::fs::canonicalize(&self.worktrees_dir),
                std::fs::canonicalize(&handle.path),
            ) {
                if canon_ws.starts_with(&canon_root) && canon_ws != canon_root {
                    let _ = tokio::fs::remove_dir_all(&canon_ws).await;
                }
            }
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

    async fn run_ephemeral_container(
        &self,
        spec: ContainerExecSpec,
    ) -> Result<ContainerExecResult> {
        let started = std::time::Instant::now();
        let bin = Self::detect_container_cli().ok_or_else(|| {
            BurlError::InvalidState(
                "ephemeral build/test containers in local mode require Docker (/var/run/docker.sock) or Podman on PATH"
                    .to_string(),
            )
        })?;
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
        let is_podman = bin.contains("podman");
        let podman_mode = if is_podman {
            detect_podman_runtime_mode()
        } else {
            PodmanRuntimeMode::Host
        };
        let is_nested_podman = matches!(podman_mode, PodmanRuntimeMode::Nested { .. });

        let host_ws = if is_nested_podman {
            spec.workspace_path.clone()
        } else {
            resolve_container_host_path(&spec.workspace_path)
        };
        let mut args = if is_podman {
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
            "app.kubernetes.io/managed-by=burl".to_string(),
            "--label".to_string(),
            format!("burl.dev/parent-job-id={}", spec.job_id),
            "--label".to_string(),
            format!("burl.dev/exec-id={}", spec.exec_id),
            "--security-opt=no-new-privileges".to_string(),
            "--cap-drop=ALL".to_string(),
            "--read-only".to_string(),
            "--pids-limit".to_string(),
            "512".to_string(),
            "--memory".to_string(),
            spec.memory_limit.clone().unwrap_or_else(|| "4g".to_string()),
            "--cpus".to_string(),
            spec.cpu_limit.clone().unwrap_or_else(|| "4".to_string()),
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

        if is_podman {
            match &podman_mode {
                PodmanRuntimeMode::Nested { keep_id, .. } => {
                    if *keep_id {
                        args.push("--userns=keep-id".to_string());
                    }
                }
                _ => {
                    args.push("--userns=keep-id".to_string());
                }
            }
        } else {
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if let Ok(meta) = std::fs::metadata("/proc/self")
                    .or_else(|_| std::fs::metadata(&self.worktrees_dir))
                {
                    args.push("--user".to_string());
                    args.push(format!("{}:{}", meta.uid(), meta.gid()));
                }
            }
        }

        let selinux_suffix = std::env::var("BURL_CONTAINER_SELINUX_RELABEL")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| s == "z" || s == "Z");
        args.push("-v".to_string());
        args.push(match selinux_suffix {
            Some(ref lbl) => format!("{}:/workspace:rw,{lbl}", host_ws.display()),
            None => format!("{}:/workspace:rw", host_ws.display()),
        });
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
            ("npm_config_cache", "/tmp/npm-cache"),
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
            "mkdir -p /tmp/home /tmp/cargo /tmp/pip-cache /tmp/uv-cache /tmp/.cache /tmp/.config /tmp/go-cache /tmp/go-mod /tmp/npm-cache && exec /bin/sh -c \"$1\""
                .to_string(),
        );
        args.push("burl-exec".to_string());
        args.push(spec.command.clone());

        let timeout_dur = std::time::Duration::from_secs(spec.timeout_secs.clamp(10, 1800));
        let mut cmd = Command::new(&bin);
        scrub_std_command_env(cmd.as_std_mut());
        cmd.args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        match tokio::time::timeout(timeout_dur, cmd.output()).await {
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
                let mut rm = Command::new(&bin);
                scrub_std_command_env(rm.as_std_mut());
                let _ = rm
                    .args(["rm", "-f", &container_name])
                    .stdin(Stdio::null())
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

fn find_in_path(program: &str) -> bool {
    let p = Path::new(program);
    if p.components().count() > 1 {
        return p.is_file();
    }
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path_var).any(|dir| dir.join(program).is_file())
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

    #[tokio::test]
    async fn gc_and_standalone_clone_respect_per_user_worktrees_partitioning() {
        let base = std::env::temp_dir().join(format!("burl-wt-user-{}", Uuid::new_v4()));
        let runner = LocalWorktreeRunner::new(base.clone()).expect("runner init");

        let alice = Uuid::new_v4();
        let known_id = Uuid::new_v4();
        let orphan_id = Uuid::new_v4();
        let known_dir = base.join("users").join(alice.to_string()).join(known_id.to_string());
        let orphan_dir = base.join("users").join(alice.to_string()).join(orphan_id.to_string());
        std::fs::create_dir_all(&known_dir).unwrap();
        std::fs::create_dir_all(&orphan_dir).unwrap();

        let mut known = HashSet::new();
        known.insert(known_id);
        let pruned = runner.gc_orphaned_worktrees(&known).await;
        assert_eq!(pruned, 1);
        assert!(known_dir.exists());
        assert!(!orphan_dir.exists());

        // Provision a standalone isolated clone inside users/<alice>/<job_id>
        let repo = base.join("src-repo");
        std::fs::create_dir_all(&repo).unwrap();
        let init = std::process::Command::new("git")
            .args(["init", "-b", "main"])
            .arg(&repo)
            .status()
            .unwrap();
        assert!(init.success());
        std::fs::write(repo.join("README.md"), "hello\n").unwrap();
        assert!(std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["add", "-A"])
            .status()
            .unwrap()
            .success());
        assert!(std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "-m",
                "init",
            ])
            .status()
            .unwrap()
            .success());

        let job_id = Uuid::new_v4();
        let handle = runner
            .provision(&RunSpec {
                job_id,
                repo_path: repo.clone(),
                base_branch: None,
                owner_user_id: Some(alice),
                isolated_clone: true,
            })
            .await
            .unwrap();

        assert!(!handle.is_worktree);
        assert!(handle
            .path
            .starts_with(base.join("users").join(alice.to_string())));
        assert!(handle.path.join(".git").is_dir());

        runner.cleanup(&handle).await.unwrap();
        assert!(!handle.path.exists());

        let _ = std::fs::remove_dir_all(&base);
    }
}
