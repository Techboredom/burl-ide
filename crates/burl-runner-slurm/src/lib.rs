use async_trait::async_trait;
use burl_core::{
    ensure_private_dir, is_allowed_launch_env, is_blocked_child_env, is_control_plane_secret_env,
    validate_container_image_ref, validate_env_key, BurlError, JobRunner, LaunchSpec, OutputChunk,
    OutputStream, RecoveredJob, RecoveredJobState, Result, RunSpec, RunningProcess,
    WorkspaceHandle, CONTROL_PLANE_SECRET_ENVS,
};
use burl_runner_local::LocalWorktreeRunner;
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot, Mutex};
use tracing::{debug, info, warn};
use uuid::Uuid;

const DEFAULT_POLL_INTERVAL_SECS: u64 = 2;

/// Configuration for dispatching and monitoring Burl jobs on HPC clusters via SLURM
/// (`sbatch` / `squeue` / `sacct` / `scancel`) over a shared filesystem (Lustre, GPFS, NFS).
#[derive(Debug, Clone)]
pub struct SlurmRunnerConfig {
    /// Shared filesystem root where per-job worktrees/clones and `.burl-slurm/` state live.
    pub worktree_root: PathBuf,
    /// Optional SLURM partition (`--partition`).
    pub partition: Option<String>,
    /// Optional SLURM account (`--account`).
    pub account: Option<String>,
    /// Optional SLURM QoS (`--qos`).
    pub qos: Option<String>,
    /// Optional wall-clock time limit (`--time`, e.g. `02:00:00`).
    pub time_limit: Option<String>,
    /// Optional memory request (`--mem`, e.g. `8G`, `16384M`).
    pub memory: Option<String>,
    /// Optional CPUs per task (`--cpus-per-task`).
    pub cpus: Option<u32>,
    /// Optional GPU specification (`--gpus`, e.g. `1` or `a100:1`).
    pub gpus: Option<String>,
    /// Optional generic resource request (`--gres`, e.g. `gpu:1`).
    pub gres: Option<String>,
    /// Optional HPC container image (`.sif` path or `docker://...`) executed via Apptainer/Singularity.
    pub container_image: Option<String>,
    /// HPC container CLI (`apptainer` or `singularity`; auto-detected when `container_image` is set).
    pub container_runtime: Option<String>,
    /// Extra validated `sbatch` arguments (e.g. `--constraint=gpu`).
    pub extra_sbatch_args: Vec<String>,
    pub sbatch_bin: String,
    pub squeue_bin: String,
    pub sacct_bin: String,
    pub scancel_bin: String,
    pub poll_interval_secs: u64,
}

impl Default for SlurmRunnerConfig {
    fn default() -> Self {
        Self {
            worktree_root: PathBuf::from(".burl-data/worktrees"),
            partition: None,
            account: None,
            qos: None,
            time_limit: None,
            memory: None,
            cpus: None,
            gpus: None,
            gres: None,
            container_image: None,
            container_runtime: None,
            extra_sbatch_args: Vec::new(),
            sbatch_bin: "sbatch".to_string(),
            squeue_bin: "squeue".to_string(),
            sacct_bin: "sacct".to_string(),
            scancel_bin: "scancel".to_string(),
            poll_interval_secs: DEFAULT_POLL_INTERVAL_SECS,
        }
    }
}

pub struct SlurmJobRunner {
    config: SlurmRunnerConfig,
    local_worktrees: Arc<LocalWorktreeRunner>,
    active_slurm_ids: Arc<Mutex<HashMap<Uuid, String>>>,
}

impl SlurmJobRunner {
    pub fn new(config: SlurmRunnerConfig) -> Result<Self> {
        validate_slurm_config(&config)?;
        let local_worktrees = Arc::new(LocalWorktreeRunner::new(config.worktree_root.clone())?);
        std::fs::create_dir_all(config.worktree_root.join(".burl-slurm"))?;
        Ok(Self {
            config,
            local_worktrees,
            active_slurm_ids: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    pub fn local_worktrees(&self) -> Arc<LocalWorktreeRunner> {
        Arc::clone(&self.local_worktrees)
    }

    pub async fn verify_cli(&self) -> Result<String> {
        let out = scrubbed_command(&self.config.sbatch_bin)
            .arg("--version")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .await
            .map_err(|e| {
                BurlError::Runner(format!(
                    "failed to invoke SLURM '{}' CLI: {e} (is SLURM client installed and on PATH?)",
                    self.config.sbatch_bin
                ))
            })?;
        if !out.status.success() {
            return Err(BurlError::Runner(format!(
                "SLURM '{}' --version failed: {}",
                self.config.sbatch_bin,
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    fn job_state_dir(&self, job_id: Uuid) -> PathBuf {
        self.config
            .worktree_root
            .join(".burl-slurm")
            .join(job_id.to_string())
    }

    async fn read_persisted_slurm_id(&self, job_id: Uuid) -> Option<String> {
        if let Some(id) = self.active_slurm_ids.lock().await.get(&job_id).cloned() {
            return Some(id);
        }
        let path = self.job_state_dir(job_id).join("slurm_job_id");
        tokio::fs::read_to_string(&path)
            .await
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    fn spawn_monitor(
        &self,
        job_id: Uuid,
        slurm_id: String,
        state_dir: PathBuf,
    ) -> RunningProcess {
        let (output_tx, output_rx) = mpsc::channel::<OutputChunk>(256);
        let (exit_tx, exit_rx) = oneshot::channel::<Result<Option<i32>>>();

        let squeue_bin = self.config.squeue_bin.clone();
        let sacct_bin = self.config.sacct_bin.clone();
        let poll_dur = std::time::Duration::from_secs(self.config.poll_interval_secs.max(1));
        let active_map = Arc::clone(&self.active_slurm_ids);

        tokio::spawn(async move {
            let log_path = state_dir.join("output.log");
            let exit_file = state_dir.join("exit_code");
            let mut read_offset: u64 = 0;
            let mut partial = String::new();

            loop {
                flush_log_lines(&log_path, &mut read_offset, &mut partial, &output_tx).await;

                if let Some(code) = read_exit_code_file(&exit_file).await {
                    // Drain any trailing log output flushed right as the script exited.
                    flush_log_lines(&log_path, &mut read_offset, &mut partial, &output_tx).await;
                    if !partial.is_empty() {
                        let _ = output_tx
                            .send(OutputChunk {
                                stream: OutputStream::Stdout,
                                line: std::mem::take(&mut partial),
                            })
                            .await;
                    }
                    active_map.lock().await.remove(&job_id);
                    let _ = exit_tx.send(Ok(Some(code)));
                    return;
                }

                match query_squeue_state(&squeue_bin, &slurm_id).await {
                    Ok(Some(SlurmQueueState::Active)) => {
                        tokio::time::sleep(poll_dur).await;
                    }
                    Ok(Some(SlurmQueueState::Terminal(code))) => {
                        flush_log_lines(&log_path, &mut read_offset, &mut partial, &output_tx)
                            .await;
                        let final_code = read_exit_code_file(&exit_file).await.or(code);
                        active_map.lock().await.remove(&job_id);
                        let _ = exit_tx.send(Ok(final_code));
                        return;
                    }
                    Ok(None) => {
                        // Job has left squeue; re-check exit_code file and sacct, allowing brief
                        // shared-filesystem flush lag (e.g. NFS/Lustre) if neither is visible yet.
                        let mut final_code = None;
                        for attempt in 0..4 {
                            flush_log_lines(&log_path, &mut read_offset, &mut partial, &output_tx)
                                .await;
                            final_code = match read_exit_code_file(&exit_file).await {
                                Some(c) => Some(c),
                                None => query_sacct_exit_code(&sacct_bin, &slurm_id).await,
                            };
                            if final_code.is_some() || attempt == 3 {
                                break;
                            }
                            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
                        }
                        if !partial.is_empty() {
                            let _ = output_tx
                                .send(OutputChunk {
                                    stream: OutputStream::Stdout,
                                    line: std::mem::take(&mut partial),
                                })
                                .await;
                        }
                        active_map.lock().await.remove(&job_id);
                        let _ = exit_tx.send(Ok(final_code));
                        return;
                    }
                    Err(err) => {
                        warn!(job_id = %job_id, slurm_id = %slurm_id, error = %err, "squeue poll error; retrying");
                        tokio::time::sleep(poll_dur).await;
                    }
                }
            }
        });

        RunningProcess { output_rx, exit_rx }
    }
}

#[async_trait]
impl JobRunner for SlurmJobRunner {
    async fn provision(&self, spec: &RunSpec) -> Result<WorkspaceHandle> {
        self.local_worktrees.provision(spec).await
    }

    async fn start(&self, handle: &WorkspaceHandle, launch: LaunchSpec) -> Result<RunningProcess> {
        let state_dir = self.job_state_dir(handle.job_id);
        ensure_private_dir(&state_dir)?;

        let log_path = state_dir.join("output.log");
        let env_path = state_dir.join("env.sh");
        let script_path = state_dir.join("run.sh");
        let exit_path = state_dir.join("exit_code");

        // Create empty output.log ahead of time so log tailing never races with sbatch
        let _ = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path);

        let env_script = build_env_script(&launch.program, &launch.args, &launch.env)?;
        write_private_file(&env_path, &env_script, 0o600)?;

        let batch_script = build_batch_script(&self.config, handle, &launch, &env_path, &exit_path)?;
        write_private_file(&script_path, &batch_script, 0o700)?;

        let sbatch_args = build_sbatch_args(&self.config, handle.job_id, &log_path, &script_path)?;
        debug!(
            job_id = %handle.job_id,
            bin = %self.config.sbatch_bin,
            args = ?sbatch_args,
            "submitting job to SLURM via sbatch"
        );

        let out = scrubbed_command(&self.config.sbatch_bin)
            .args(&sbatch_args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .await
            .map_err(|e| {
                BurlError::Runner(format!(
                    "failed executing SLURM '{}': {e}",
                    self.config.sbatch_bin
                ))
            })?;

        if !out.status.success() {
            return Err(BurlError::Runner(format!(
                "sbatch submission failed (exit {:?}): {}",
                out.status.code(),
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }

        let stdout = String::from_utf8_lossy(&out.stdout);
        let slurm_id = parse_sbatch_parsable_output(&stdout).ok_or_else(|| {
            BurlError::Runner(format!(
                "unexpected sbatch --parsable output: '{}'",
                stdout.trim()
            ))
        })?;

        let _ = tokio::fs::write(state_dir.join("slurm_job_id"), &slurm_id).await;
        self.active_slurm_ids
            .lock()
            .await
            .insert(handle.job_id, slurm_id.clone());

        info!(
            job_id = %handle.job_id,
            slurm_job_id = %slurm_id,
            partition = ?self.config.partition,
            "submitted Burl job to SLURM"
        );

        Ok(self.spawn_monitor(handle.job_id, slurm_id, state_dir))
    }

    async fn cancel(&self, job_id: Uuid) -> Result<()> {
        let Some(slurm_id) = self.read_persisted_slurm_id(job_id).await else {
            return Ok(());
        };
        let out = scrubbed_command(&self.config.scancel_bin)
            .arg(&slurm_id)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()
            .await
            .map_err(|e| {
                BurlError::Runner(format!(
                    "failed executing SLURM '{}': {e}",
                    self.config.scancel_bin
                ))
            })?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            if !stderr.to_ascii_lowercase().contains("invalid job id") {
                warn!(
                    job_id = %job_id,
                    slurm_job_id = %slurm_id,
                    stderr = %stderr.trim(),
                    "scancel returned non-zero status"
                );
            }
        }
        self.active_slurm_ids.lock().await.remove(&job_id);
        Ok(())
    }

    async fn reconcile(&self) -> Result<Vec<RecoveredJob>> {
        let root = self.config.worktree_root.join(".burl-slurm");
        if !root.is_dir() {
            return Ok(Vec::new());
        }
        let mut recovered = Vec::new();
        let Ok(rd) = std::fs::read_dir(&root) else {
            return Ok(Vec::new());
        };
        for entry in rd.flatten() {
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            let Ok(job_id) = Uuid::parse_str(name_str) else {
                continue;
            };
            let state_dir = entry.path();
            let slurm_id_path = state_dir.join("slurm_job_id");
            let Ok(raw_id) = std::fs::read_to_string(&slurm_id_path) else {
                continue;
            };
            let slurm_id = raw_id.trim().to_string();
            if slurm_id.is_empty() {
                continue;
            }
            if let Some(code) = read_exit_code_file(&state_dir.join("exit_code")).await {
                let state = if code == 0 {
                    RecoveredJobState::Succeeded { exit_code: Some(0) }
                } else {
                    RecoveredJobState::Failed {
                        exit_code: Some(code),
                        message: Some(format!("SLURM job {slurm_id} exited with code {code}")),
                    }
                };
                recovered.push(RecoveredJob { job_id, state });
                continue;
            }
            match query_squeue_state(&self.config.squeue_bin, &slurm_id).await {
                Ok(Some(SlurmQueueState::Active)) => {
                    self.active_slurm_ids
                        .lock()
                        .await
                        .insert(job_id, slurm_id);
                    recovered.push(RecoveredJob {
                        job_id,
                        state: RecoveredJobState::Running,
                    });
                }
                Ok(Some(SlurmQueueState::Terminal(code))) => {
                    let state = if code == Some(0) {
                        RecoveredJobState::Succeeded { exit_code: Some(0) }
                    } else {
                        RecoveredJobState::Failed {
                            exit_code: code,
                            message: Some(format!("SLURM job {slurm_id} ended with code {code:?}")),
                        }
                    };
                    recovered.push(RecoveredJob { job_id, state });
                }
                Ok(None) => {
                    let code = query_sacct_exit_code(&self.config.sacct_bin, &slurm_id).await;
                    let state = if code == Some(0) {
                        RecoveredJobState::Succeeded { exit_code: Some(0) }
                    } else {
                        RecoveredJobState::Failed {
                            exit_code: code,
                            message: Some(format!(
                                "SLURM job {slurm_id} is no longer in squeue (exit_code={code:?})"
                            )),
                        }
                    };
                    recovered.push(RecoveredJob { job_id, state });
                }
                Err(_) => {}
            }
        }
        Ok(recovered)
    }

    async fn attach_running(&self, job_id: Uuid) -> Result<Option<RunningProcess>> {
        let Some(slurm_id) = self.read_persisted_slurm_id(job_id).await else {
            return Ok(None);
        };
        let state_dir = self.job_state_dir(job_id);
        if !state_dir.is_dir() {
            return Ok(None);
        }
        Ok(Some(self.spawn_monitor(job_id, slurm_id, state_dir)))
    }

    async fn cleanup(&self, handle: &WorkspaceHandle) -> Result<()> {
        let _ = self.cancel(handle.job_id).await;
        let state_dir = self.job_state_dir(handle.job_id);
        if state_dir.exists() {
            let _ = tokio::fs::remove_dir_all(&state_dir).await;
        }
        self.local_worktrees.cleanup(handle).await
    }
}

// ---------------------------------------------------------------------------
// Pure Helpers (Validation, Script & Arg Builders, SLURM Parsers)
// ---------------------------------------------------------------------------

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

fn validate_slurm_token(val: &str, label: &str) -> Result<String> {
    let trimmed = val.trim();
    if trimmed.is_empty()
        || trimmed.len() > 128
        || trimmed.starts_with('-')
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':' | ',' | '/'))
    {
        return Err(BurlError::InvalidRequest(format!(
            "invalid SLURM {label} value '{val}'"
        )));
    }
    Ok(trimmed.to_string())
}

pub fn validate_slurm_config(cfg: &SlurmRunnerConfig) -> Result<()> {
    if let Some(ref p) = cfg.partition {
        validate_slurm_token(p, "partition")?;
    }
    if let Some(ref a) = cfg.account {
        validate_slurm_token(a, "account")?;
    }
    if let Some(ref q) = cfg.qos {
        validate_slurm_token(q, "qos")?;
    }
    if let Some(ref t) = cfg.time_limit {
        validate_slurm_token(t, "time_limit")?;
    }
    if let Some(ref m) = cfg.memory {
        validate_slurm_token(m, "memory")?;
    }
    if let Some(c) = cfg.cpus {
        if c == 0 || c > 4096 {
            return Err(BurlError::InvalidRequest(format!(
                "invalid SLURM cpus '{c}': must be 1..=4096"
            )));
        }
    }
    if let Some(ref g) = cfg.gpus {
        validate_slurm_token(g, "gpus")?;
    }
    if let Some(ref gres) = cfg.gres {
        validate_slurm_token(gres, "gres")?;
    }
    if let Some(ref img) = cfg.container_image {
        let trimmed = img.trim();
        if trimmed.is_empty() {
            return Err(BurlError::InvalidRequest(
                "SLURM container_image cannot be empty".to_string(),
            ));
        }
        if let Some(oci) = trimmed.strip_prefix("docker://") {
            validate_container_image_ref(oci)?;
        } else if trimmed.starts_with('-') || trimmed.chars().any(|c| c.is_control()) {
            return Err(BurlError::InvalidRequest(format!(
                "invalid SLURM container image path '{trimmed}'"
            )));
        }
    }
    if let Some(ref rt) = cfg.container_runtime {
        let norm = rt.trim().to_ascii_lowercase();
        if !matches!(norm.as_str(), "apptainer" | "singularity" | "none") {
            return Err(BurlError::InvalidRequest(format!(
                "invalid SLURM container runtime '{rt}' (expected apptainer, singularity, or none)"
            )));
        }
    }
    for extra in &cfg.extra_sbatch_args {
        let t = extra.trim();
        if t.is_empty() || t.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err(BurlError::InvalidRequest(format!(
                "invalid SLURM extra sbatch arg '{extra}'"
            )));
        }
    }
    Ok(())
}

pub fn build_sbatch_args(
    cfg: &SlurmRunnerConfig,
    job_id: Uuid,
    log_path: &Path,
    script_path: &Path,
) -> Result<Vec<String>> {
    validate_slurm_config(cfg)?;
    let short = &job_id.simple().to_string()[..12];
    let mut args = vec![
        "--parsable".to_string(),
        format!("--job-name=burl-{short}"),
        format!("--output={}", log_path.display()),
        "--open-mode=append".to_string(),
    ];
    if let Some(ref p) = cfg.partition {
        args.push(format!("--partition={}", p.trim()));
    }
    if let Some(ref a) = cfg.account {
        args.push(format!("--account={}", a.trim()));
    }
    if let Some(ref q) = cfg.qos {
        args.push(format!("--qos={}", q.trim()));
    }
    if let Some(ref t) = cfg.time_limit {
        args.push(format!("--time={}", t.trim()));
    }
    if let Some(ref m) = cfg.memory {
        args.push(format!("--mem={}", m.trim()));
    }
    if let Some(c) = cfg.cpus {
        args.push(format!("--cpus-per-task={c}"));
    }
    if let Some(ref g) = cfg.gpus {
        args.push(format!("--gpus={}", g.trim()));
    }
    if let Some(ref gres) = cfg.gres {
        args.push(format!("--gres={}", gres.trim()));
    }
    for extra in &cfg.extra_sbatch_args {
        args.push(extra.trim().to_string());
    }
    args.push(script_path.display().to_string());
    Ok(args)
}

fn posix_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\"'\"'"))
}

fn build_env_script(
    program: &str,
    args: &[String],
    env: &HashMap<String, String>,
) -> Result<String> {
    let mut out = String::from("#!/usr/bin/env bash\n");
    let mut keys: Vec<&String> = env.keys().collect();
    keys.sort();
    for k in keys {
        if validate_env_key(k).is_err() {
            continue;
        }
        if is_control_plane_secret_env(k) || is_blocked_child_env(k) {
            continue;
        }
        if !is_allowed_launch_env(program, args, k) {
            continue;
        }
        if let Some(v) = env.get(k) {
            if !v.contains('\0') {
                out.push_str(&format!("export {k}={}\n", posix_quote(v)));
            }
        }
    }
    Ok(out)
}

pub fn build_batch_script(
    cfg: &SlurmRunnerConfig,
    handle: &WorkspaceHandle,
    launch: &LaunchSpec,
    env_path: &Path,
    exit_path: &Path,
) -> Result<String> {
    let cwd = if launch.cwd.as_os_str().is_empty() {
        &handle.path
    } else {
        &launch.cwd
    };

    let mut cmd_parts = vec![posix_quote(&launch.program)];
    for arg in &launch.args {
        cmd_parts.push(posix_quote(arg));
    }
    let raw_cmd = cmd_parts.join(" ");

    let exec_line = if let Some(ref img) = cfg.container_image {
        let rt = cfg
            .container_runtime
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("none"))
            .unwrap_or("apptainer");
        let bind_ws = format!("{}:{}", handle.path.display(), handle.path.display());
        format!(
            "{} exec --cleanenv --pwd {} --bind {} {} {}",
            posix_quote(rt),
            posix_quote(&cwd.display().to_string()),
            posix_quote(&bind_ws),
            posix_quote(img.trim()),
            raw_cmd
        )
    } else {
        raw_cmd
    };

    let script = format!(
        "#!/usr/bin/env bash\n\
         set +e\n\
         source {}\n\
         cd {} || exit 1\n\
         {}\n\
         BURL_EC=$?\n\
         printf '%s\\n' \"$BURL_EC\" > {}.tmp && mv {}.tmp {}\n\
         exit \"$BURL_EC\"\n",
        posix_quote(&env_path.display().to_string()),
        posix_quote(&cwd.display().to_string()),
        exec_line,
        posix_quote(&exit_path.display().to_string()),
        posix_quote(&exit_path.display().to_string()),
        posix_quote(&exit_path.display().to_string()),
    );
    Ok(script)
}

fn write_private_file(path: &Path, content: &str, mode: u32) -> Result<()> {
    std::fs::write(path, content)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
    }
    #[cfg(not(unix))]
    let _ = mode;
    Ok(())
}

/// Parses `sbatch --parsable` stdout (`"12345"` or `"12345;cluster_name"`).
pub fn parse_sbatch_parsable_output(stdout: &str) -> Option<String> {
    let first_line = stdout.lines().find(|l| !l.trim().is_empty())?.trim();
    let id_part = first_line.split(';').next()?.trim();
    if !id_part.is_empty() && id_part.chars().all(|c| c.is_ascii_digit() || c == '_') {
        Some(id_part.to_string())
    } else {
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlurmQueueState {
    Active,
    Terminal(Option<i32>),
}

/// Classifies a SLURM state string from `squeue -h -o "%T"`.
pub fn classify_slurm_state(raw: &str) -> Option<SlurmQueueState> {
    let state = raw.trim().to_ascii_uppercase();
    if state.is_empty() {
        return None;
    }
    let base = state.split_whitespace().next().unwrap_or("");
    match base {
        "PENDING" | "CONFIGURING" | "RUNNING" | "COMPLETING" | "RESIZING" | "SUSPENDED"
        | "REQUEUED" | "STAGE_OUT" | "PD" | "R" | "CG" | "CF" => Some(SlurmQueueState::Active),
        "COMPLETED" | "CD" => Some(SlurmQueueState::Terminal(Some(0))),
        "CANCELLED" | "CANCELLED+" | "CA" => Some(SlurmQueueState::Terminal(Some(143))),
        "TIMEOUT" | "TO" => Some(SlurmQueueState::Terminal(Some(124))),
        "FAILED" | "OUT_OF_MEMORY" | "NODE_FAIL" | "PREEMPTED" | "BOOT_FAIL" | "DEADLINE"
        | "F" | "OOM" | "NF" | "PR" => Some(SlurmQueueState::Terminal(Some(1))),
        _ => Some(SlurmQueueState::Active),
    }
}

/// Parses `sacct -n -X -P -j <id> -o State,ExitCode` (e.g. `COMPLETED|0:0`, `FAILED|1:0`).
pub fn parse_sacct_exit_code(stdout: &str) -> Option<i32> {
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut cols = trimmed.split('|');
        let state = cols.next().unwrap_or("").trim();
        let exit_col = cols.next().unwrap_or("").trim();
        if let Some((code_str, sig_str)) = exit_col.split_once(':') {
            if let Ok(code) = code_str.parse::<i32>() {
                if code != 0 {
                    return Some(code);
                }
                if let Ok(sig) = sig_str.parse::<i32>() {
                    if sig > 0 {
                        return Some(128 + sig);
                    }
                }
                if state.eq_ignore_ascii_case("COMPLETED") {
                    return Some(0);
                }
            }
        }
        if let Some(SlurmQueueState::Terminal(code)) = classify_slurm_state(state) {
            return code;
        }
    }
    None
}

async fn query_squeue_state(squeue_bin: &str, slurm_id: &str) -> Result<Option<SlurmQueueState>> {
    let out = scrubbed_command(squeue_bin)
        .args(["-h", "-j", slurm_id, "-o", "%T"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await
        .map_err(|e| BurlError::Runner(format!("squeue failed: {e}")))?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        if stderr.to_ascii_lowercase().contains("invalid job id") {
            return Ok(None);
        }
        return Err(BurlError::Runner(format!(
            "squeue returned {}: {}",
            out.status,
            stderr.trim()
        )));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let first = text.lines().find(|l| !l.trim().is_empty());
    Ok(first.and_then(classify_slurm_state))
}

async fn query_sacct_exit_code(sacct_bin: &str, slurm_id: &str) -> Option<i32> {
    let out = scrubbed_command(sacct_bin)
        .args(["-n", "-X", "-P", "-j", slurm_id, "-o", "State,ExitCode"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_sacct_exit_code(&String::from_utf8_lossy(&out.stdout))
}

async fn read_exit_code_file(path: &Path) -> Option<i32> {
    let raw = tokio::fs::read_to_string(path).await.ok()?;
    raw.trim().parse::<i32>().ok()
}

async fn flush_log_lines(
    log_path: &Path,
    offset: &mut u64,
    partial: &mut String,
    tx: &mpsc::Sender<OutputChunk>,
) {
    let path = log_path.to_path_buf();
    let start = *offset;
    let chunk = tokio::task::spawn_blocking(move || -> Option<(Vec<u8>, u64)> {
        let mut f = std::fs::File::open(&path).ok()?;
        let len = f.metadata().ok()?.len();
        if len <= start {
            return None;
        }
        f.seek(SeekFrom::Start(start)).ok()?;
        let mut buf = Vec::with_capacity((len - start).min(256 * 1024) as usize);
        f.read_to_end(&mut buf).ok()?;
        let new_off = start + buf.len() as u64;
        Some((buf, new_off))
    })
    .await
    .ok()
    .flatten();

    let Some((bytes, new_off)) = chunk else {
        return;
    };
    *offset = new_off;
    partial.push_str(&String::from_utf8_lossy(&bytes));
    while let Some(pos) = partial.find('\n') {
        let mut line = partial.drain(..=pos).collect::<String>();
        if line.ends_with('\n') {
            line.pop();
        }
        if line.ends_with('\r') {
            line.pop();
        }
        let _ = tx
            .send(OutputChunk {
                stream: OutputStream::Stdout,
                line,
            })
            .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_and_builds_sbatch_args_and_parsers() {
        let cfg = SlurmRunnerConfig {
            worktree_root: PathBuf::from("/shared/burl/worktrees"),
            partition: Some("gpu-a100".into()),
            account: Some("research_proj".into()),
            qos: Some("normal".into()),
            time_limit: Some("02:00:00".into()),
            memory: Some("16G".into()),
            cpus: Some(8),
            gpus: Some("a100:1".into()),
            gres: None,
            container_image: Some("docker://ghcr.io/burl-dev/burl-agent:latest".into()),
            container_runtime: Some("apptainer".into()),
            extra_sbatch_args: vec!["--constraint=nvme".into()],
            ..Default::default()
        };
        let job_id = Uuid::new_v4();
        let args = build_sbatch_args(
            &cfg,
            job_id,
            Path::new("/shared/out.log"),
            Path::new("/shared/run.sh"),
        )
        .unwrap();
        assert!(args.contains(&"--parsable".to_string()));
        assert!(args.contains(&"--partition=gpu-a100".to_string()));
        assert!(args.contains(&"--account=research_proj".to_string()));
        assert!(args.contains(&"--time=02:00:00".to_string()));
        assert!(args.contains(&"--mem=16G".to_string()));
        assert!(args.contains(&"--cpus-per-task=8".to_string()));
        assert!(args.contains(&"--gpus=a100:1".to_string()));
        assert!(args.contains(&"--constraint=nvme".to_string()));

        assert_eq!(parse_sbatch_parsable_output("987654\n"), Some("987654".into()));
        assert_eq!(
            parse_sbatch_parsable_output("987654;hpc-cluster\n"),
            Some("987654".into())
        );
        assert_eq!(parse_sbatch_parsable_output("error: invalid\n"), None);

        assert_eq!(classify_slurm_state("PENDING"), Some(SlurmQueueState::Active));
        assert_eq!(classify_slurm_state("RUNNING"), Some(SlurmQueueState::Active));
        assert_eq!(
            classify_slurm_state("COMPLETED"),
            Some(SlurmQueueState::Terminal(Some(0)))
        );
        assert_eq!(
            classify_slurm_state("TIMEOUT"),
            Some(SlurmQueueState::Terminal(Some(124)))
        );
        assert_eq!(parse_sacct_exit_code("COMPLETED|0:0\n"), Some(0));
        assert_eq!(parse_sacct_exit_code("FAILED|2:0\n"), Some(2));
        assert_eq!(parse_sacct_exit_code("CANCELLED|0:15\n"), Some(143));

        // Reject shell-injection characters in partition
        let mut bad = cfg.clone();
        bad.partition = Some("gpu; rm -rf /".into());
        assert!(validate_slurm_config(&bad).is_err());
    }

    #[tokio::test]
    async fn end_to_end_slurm_runner_with_mock_cli_streams_output_and_exit_code() {
        let tmp = std::env::temp_dir().join(format!("burl-slurm-test-{}", Uuid::new_v4()));
        let bin_dir = tmp.join("bin");
        let worktrees = tmp.join("worktrees");
        let repo = tmp.join("repo");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(&worktrees).unwrap();
        std::fs::create_dir_all(&repo).unwrap();

        // Create mock `sbatch` that executes the batch script in the background, records its PID
        // so mock `squeue` reports RUNNING until it exits, and redirects output to --output.
        let mock_sbatch = bin_dir.join("sbatch");
        let mock_squeue = bin_dir.join("squeue");
        let mock_sacct = bin_dir.join("sacct");
        let mock_scancel = bin_dir.join("scancel");
        let pid_file = tmp.join("mock_slurm.pid");

        write_private_file(
            &mock_sbatch,
            &format!(
                "#!/usr/bin/env bash\n\
                 OUT=\"\"\n\
                 SCRIPT=\"\"\n\
                 for a in \"$@\"; do\n\
                   case \"$a\" in\n\
                     --output=*) OUT=\"${{a#--output=}}\" ;;\n\
                     -*) ;;\n\
                     *) SCRIPT=\"$a\" ;;\n\
                   esac\n\
                 done\n\
                 bash \"$SCRIPT\" >> \"$OUT\" 2>&1 &\n\
                 echo \"$!\" > {}\n\
                 echo \"424242\"\n",
                posix_quote(&pid_file.display().to_string())
            ),
            0o755,
        )
        .unwrap();
        write_private_file(
            &mock_squeue,
            &format!(
                "#!/usr/bin/env bash\n\
                 PID_FILE={}\n\
                 if [ -f \"$PID_FILE\" ]; then\n\
                   PID=$(cat \"$PID_FILE\")\n\
                   if [ -n \"$PID\" ] && kill -0 \"$PID\" 2>/dev/null; then\n\
                     echo \"RUNNING\"\n\
                   fi\n\
                 fi\n\
                 exit 0\n",
                posix_quote(&pid_file.display().to_string())
            ),
            0o755,
        )
        .unwrap();
        write_private_file(&mock_sacct, "#!/usr/bin/env bash\nexit 0\n", 0o755).unwrap();
        write_private_file(&mock_scancel, "#!/usr/bin/env bash\nexit 0\n", 0o755).unwrap();

        let cfg = SlurmRunnerConfig {
            worktree_root: worktrees.clone(),
            partition: Some("debug".into()),
            sbatch_bin: mock_sbatch.display().to_string(),
            squeue_bin: mock_squeue.display().to_string(),
            sacct_bin: mock_sacct.display().to_string(),
            scancel_bin: mock_scancel.display().to_string(),
            poll_interval_secs: 1,
            ..Default::default()
        };
        let runner = SlurmJobRunner::new(cfg).unwrap();
        let job_id = Uuid::new_v4();
        let handle = runner
            .provision(&RunSpec {
                job_id,
                repo_path: repo.clone(),
                base_branch: None,
                owner_user_id: None,
                isolated_clone: false,
            })
            .await
            .unwrap();

        let mut env = HashMap::new();
        env.insert("BURL_JOB_ID".into(), job_id.to_string());
        let mut proc = runner
            .start(
                &handle,
                LaunchSpec {
                    program: "/bin/sh".into(),
                    args: vec!["-c".into(), "echo hello-from-slurm; echo line-2".into()],
                    env,
                    cwd: handle.path.clone(),
                },
            )
            .await
            .unwrap();

        let mut lines = Vec::new();
        while let Some(chunk) = proc.output_rx.recv().await {
            lines.push(chunk.line);
        }
        let exit = proc.exit_rx.await.unwrap().unwrap();
        assert_eq!(exit, Some(0));
        assert!(lines.iter().any(|l| l.contains("hello-from-slurm")), "{lines:?}");
        assert!(lines.iter().any(|l| l.contains("line-2")), "{lines:?}");

        let rec = runner.reconcile().await.unwrap();
        assert_eq!(rec.len(), 1);
        assert_eq!(rec[0].state, RecoveredJobState::Succeeded { exit_code: Some(0) });

        runner.cleanup(&handle).await.unwrap();
        assert!(!worktrees.join(".burl-slurm").join(job_id.to_string()).exists());

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
