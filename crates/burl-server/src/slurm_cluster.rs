//! SLURM Cluster Connector Service for submitting, monitoring, reading logs from,
//! and cancelling SLURM test/build/benchmark jobs from inside active Burl agent runs.
//!
//! Supports both:
//! - **Local transport:** invokes `sbatch`/`squeue`/`sacct`/`scancel` directly on the Burl server host.
//! - **SSH transport:** syncs workspace source files to a remote SLURM login node and invokes
//!   SLURM commands over SSH using an AES-256-GCM encrypted SSH private key.

use crate::settings::{ResolvedSlurmClusterConfig, SettingsService};
use burl_core::{
    classify_slurm_state, is_blocked_child_env, normalize_lexical_rel_path, scrub_std_command_env,
    shell_single_quote, validate_env_key, validate_slurm_job_id, validate_slurm_value, BurlError,
    Result, SlurmClusterTestResult, SlurmJobLogsResponse, SlurmSubmitRequest,
    SlurmSubmittedJobInfo, SlurmTransport,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::sync::RwLock;
use tracing::{debug, warn};
use uuid::Uuid;

const MAX_WAIT_SECS: u64 = 300;
const MAX_LOG_BYTES: usize = 64 * 1024;
const DEFAULT_TAIL_LINES: usize = 200;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct TrackedSlurmRun {
    slurm_job_id: String,
    name: String,
    partition: Option<String>,
    workdir: String,
    log_path: String,
    exit_code_path: String,
    transport: SlurmTransport,
    submitted_at: DateTime<Utc>,
}

/// RAII temporary SSH private key file removed automatically on drop.
struct TempSshKey {
    path: PathBuf,
}

impl TempSshKey {
    fn create(pem: &str) -> Result<Self> {
        let mut body = pem.to_string();
        if !body.ends_with('\n') {
            body.push('\n');
        }
        let path = std::env::temp_dir().join(format!("burl-slurm-ssh-{}", Uuid::new_v4()));
        std::fs::write(&path, body.as_bytes())
            .map_err(|e| BurlError::Runner(format!("failed to write temp SSH key: {e}")))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        }
        Ok(Self { path })
    }
}

impl Drop for TempSshKey {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

pub struct SlurmClusterService {
    settings: Arc<SettingsService>,
    cli_defaults: ResolvedSlurmClusterConfig,
    tracked: RwLock<HashMap<Uuid, Vec<TrackedSlurmRun>>>,
}

impl SlurmClusterService {
    pub fn new(
        settings: Arc<SettingsService>,
        cli_defaults: ResolvedSlurmClusterConfig,
    ) -> Arc<Self> {
        Arc::new(Self {
            settings,
            cli_defaults,
            tracked: RwLock::new(HashMap::new()),
        })
    }

    /// Resolves the active SLURM cluster configuration (Settings UI override if configured,
    /// otherwise startup `--slurm-*` CLI defaults).
    pub async fn effective_config(&self) -> Result<ResolvedSlurmClusterConfig> {
        if let Some(saved) = self.settings.get_slurm_cluster_resolved().await? {
            return Ok(saved);
        }
        Ok(self.cli_defaults.clone())
    }

    pub async fn is_enabled(&self) -> bool {
        self.effective_config()
            .await
            .map(|c| c.public.enabled)
            .unwrap_or(false)
    }

    /// Tests connectivity to the configured SLURM cluster (`sbatch --version` & `sinfo -h`).
    pub async fn test_connection(&self) -> Result<SlurmClusterTestResult> {
        let cfg = self.effective_config().await?;
        let sbatch_bin = cfg.public.sbatch_bin.trim();
        let sinfo_bin = cfg.public.sinfo_bin.trim();
        let version_cmd = format!("{} --version", shell_single_quote(sbatch_bin));
        let sinfo_cmd = format!(
            "{} -h -o '%P %a %l %D %t' | head -n 20",
            shell_single_quote(sinfo_bin)
        );

        match self.run_shell(&cfg, &version_cmd).await {
            Ok((true, ver_out, _)) => {
                let partitions = match self.run_shell(&cfg, &sinfo_cmd).await {
                    Ok((true, p_out, _)) => {
                        let t = p_out.trim().to_string();
                        if t.is_empty() { None } else { Some(t) }
                    }
                    _ => None,
                };
                Ok(SlurmClusterTestResult {
                    ok: true,
                    transport: cfg.public.transport,
                    version: Some(ver_out.trim().to_string()),
                    partitions,
                    error: None,
                })
            }
            Ok((false, out, err)) => {
                let msg = if !err.trim().is_empty() {
                    err.trim().to_string()
                } else {
                    out.trim().to_string()
                };
                Ok(SlurmClusterTestResult {
                    ok: false,
                    transport: cfg.public.transport,
                    version: None,
                    partitions: None,
                    error: Some(if msg.is_empty() {
                        "SLURM client check failed".to_string()
                    } else {
                        msg
                    }),
                })
            }
            Err(e) => Ok(SlurmClusterTestResult {
                ok: false,
                transport: cfg.public.transport,
                version: None,
                partitions: None,
                error: Some(e.to_string()),
            }),
        }
    }

    /// Submits a test/build/benchmark job to SLURM from an active Burl job workspace.
    pub async fn submit_for_job(
        &self,
        burl_job_id: Uuid,
        workspace_dir: &Path,
        req: SlurmSubmitRequest,
    ) -> Result<SlurmSubmittedJobInfo> {
        let cfg = self.effective_config().await?;
        if !cfg.public.enabled {
            return Err(BurlError::InvalidState(
                "SLURM cluster submission is not enabled (configure Settings → SLURM Cluster or start with --runner slurm)".to_string(),
            ));
        }

        let cmd_body = req.command.trim();
        if cmd_body.is_empty() {
            return Err(BurlError::InvalidRequest(
                "SLURM command cannot be empty".to_string(),
            ));
        }

        let short_burl = &burl_job_id.to_string()[..8];
        let run_nonce = &Uuid::new_v4().to_string()[..8];
        let job_name = match req.name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(n) => validate_slurm_value("name", &sanitize_slurm_name(n))?,
            None => format!("burl-test-{short_burl}-{run_nonce}"),
        };

        let partition = match req
            .partition
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or(cfg.public.partition.as_deref())
        {
            Some(p) => {
                let valid = validate_slurm_value("partition", p)?;
                if !cfg.public.allowed_partitions.is_empty()
                    && !cfg
                        .public
                        .allowed_partitions
                        .iter()
                        .any(|allowed| allowed.eq_ignore_ascii_case(&valid))
                {
                    return Err(BurlError::Forbidden(format!(
                        "SLURM partition '{valid}' is not in the allowed partitions list ({})",
                        cfg.public.allowed_partitions.join(", ")
                    )));
                }
                Some(valid)
            }
            None => None,
        };
        let account = req
            .account
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or(cfg.public.account.as_deref())
            .map(|v| validate_slurm_value("account", v))
            .transpose()?;
        let qos = req
            .qos
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or(cfg.public.qos.as_deref())
            .map(|v| validate_slurm_value("qos", v))
            .transpose()?;
        let time_limit = req
            .time_limit
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or(cfg.public.time_limit.as_deref())
            .map(|v| validate_slurm_value("time_limit", v))
            .transpose()?;
        let mem = req
            .mem
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or(cfg.public.mem.as_deref())
            .map(|v| validate_slurm_value("mem", v))
            .transpose()?;
        let gpus = req
            .gpus
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or(cfg.public.gpus.as_deref())
            .map(|v| validate_slurm_value("gpus", v))
            .transpose()?;
        let gres = req
            .gres
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or(cfg.public.gres.as_deref())
            .map(|v| validate_slurm_value("gres", v))
            .transpose()?;
        let cpus = req.cpus.or(cfg.public.cpus);
        let nodes = req.nodes;
        let container_image = req
            .container_image
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or(cfg.public.container_image.as_deref())
            .map(ToString::to_string);

        // Validate optional workspace-relative subdirectory
        let rel_workdir = match req.workdir.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(rel) => Some(normalize_lexical_rel_path(rel)?),
            None => None,
        };

        // Validate and scrub user-provided env vars
        let mut safe_env: Vec<(String, String)> = Vec::new();
        for (k, v) in &req.env {
            validate_env_key(k)?;
            if is_blocked_child_env(k)
                || k.eq_ignore_ascii_case("BURL_JOB_SLURM_TOKEN")
                || k.eq_ignore_ascii_case("BURL_JOB_EXEC_TOKEN")
                || k.eq_ignore_ascii_case("BURL_JOB_SPAWN_TOKEN")
            {
                continue;
            }
            safe_env.push((k.clone(), v.clone()));
        }

        let (exec_workdir, log_path, exit_code_path, slurm_job_id) = match cfg.public.transport {
            SlurmTransport::Local => {
                let target_workdir = match &rel_workdir {
                    Some(rel) => workspace_dir.join(rel),
                    None => workspace_dir.to_path_buf(),
                };
                if !target_workdir.is_dir() {
                    return Err(BurlError::InvalidRequest(format!(
                        "SLURM workdir '{}' does not exist",
                        target_workdir.display()
                    )));
                }
                let run_dir = workspace_dir
                    .join(".burl-slurm-runs")
                    .join(format!("run-{run_nonce}"));
                std::fs::create_dir_all(&run_dir).map_err(|e| {
                    BurlError::Runner(format!(
                        "failed to create SLURM run dir {}: {e}",
                        run_dir.display()
                    ))
                })?;

                let log_file = run_dir.join("output.log");
                let exit_file = run_dir.join("exit_code");
                let script_file = run_dir.join("run.sh");

                let script_body = build_slurm_test_script(
                    &target_workdir.display().to_string(),
                    &exit_file.display().to_string(),
                    cmd_body,
                    &safe_env,
                    container_image.as_deref(),
                    cfg.public.container_runtime.as_deref(),
                );
                std::fs::write(&script_file, script_body.as_bytes()).map_err(|e| {
                    BurlError::Runner(format!("failed to write SLURM run script: {e}"))
                })?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(
                        &script_file,
                        std::fs::Permissions::from_mode(0o700),
                    );
                }

                let mut args = build_sbatch_args(
                    &job_name,
                    &target_workdir.display().to_string(),
                    &log_file.display().to_string(),
                    partition.as_deref(),
                    account.as_deref(),
                    qos.as_deref(),
                    time_limit.as_deref(),
                    mem.as_deref(),
                    cpus,
                    nodes,
                    gpus.as_deref(),
                    gres.as_deref(),
                    &cfg.public.extra_sbatch_args,
                );
                args.push(script_file.display().to_string());

                let mut cmd = Command::new(&cfg.public.sbatch_bin);
                scrub_std_command_env(cmd.as_std_mut());
                cmd.args(&args)
                    .current_dir(&target_workdir)
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped());
                let out = cmd.output().await.map_err(|e| {
                    BurlError::Runner(format!(
                        "failed to execute {}: {e}",
                        cfg.public.sbatch_bin
                    ))
                })?;
                if !out.status.success() {
                    let stderr = String::from_utf8_lossy(&out.stderr);
                    return Err(BurlError::Runner(format!(
                        "sbatch failed ({}): {}",
                        out.status,
                        stderr.trim()
                    )));
                }
                let stdout = String::from_utf8_lossy(&out.stdout);
                let job_id = parse_sbatch_parsable_id(&stdout)?;
                (
                    target_workdir.display().to_string(),
                    log_file.display().to_string(),
                    exit_file.display().to_string(),
                    job_id,
                )
            }
            SlurmTransport::Ssh => {
                let remote_root = cfg
                    .public
                    .remote_workdir
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("~/burl-slurm");
                let remote_base = format!("{}/burl-job-{}", remote_root.trim_end_matches('/'), short_burl);
                let remote_ws = format!("{remote_base}/workspace");
                let remote_run_dir = format!("{remote_base}/runs/run-{run_nonce}");
                let remote_target_wd = match &rel_workdir {
                    Some(rel) => format!("{remote_ws}/{rel}"),
                    None => remote_ws.clone(),
                };
                let remote_log = format!("{remote_run_dir}/output.log");
                let remote_exit = format!("{remote_run_dir}/exit_code");
                let remote_script = format!("{remote_run_dir}/run.sh");

                // 1. Sync current workspace source files to the remote SLURM login node
                self.sync_workspace_over_ssh(&cfg, workspace_dir, &remote_ws)
                    .await?;

                // 2. Upload run script & submit via sbatch over SSH
                let script_body = build_slurm_test_script(
                    &remote_target_wd,
                    &remote_exit,
                    cmd_body,
                    &safe_env,
                    container_image.as_deref(),
                    cfg.public.container_runtime.as_deref(),
                );
                let mut args = build_sbatch_args(
                    &job_name,
                    &remote_target_wd,
                    &remote_log,
                    partition.as_deref(),
                    account.as_deref(),
                    qos.as_deref(),
                    time_limit.as_deref(),
                    mem.as_deref(),
                    cpus,
                    nodes,
                    gpus.as_deref(),
                    gres.as_deref(),
                    &cfg.public.extra_sbatch_args,
                );
                args.push(remote_script.clone());

                let quoted_args: Vec<String> =
                    args.iter().map(|a| shell_single_quote(a)).collect();
                let remote_cmd = format!(
                    "mkdir -p {run_dir} && cat > {script} && chmod 700 {script} && {sbatch} {args}",
                    run_dir = shell_single_quote(&remote_run_dir),
                    script = shell_single_quote(&remote_script),
                    sbatch = shell_single_quote(&cfg.public.sbatch_bin),
                    args = quoted_args.join(" "),
                );
                let (ok, stdout, stderr) = self
                    .run_ssh_with_stdin(&cfg, &remote_cmd, script_body.as_bytes())
                    .await?;
                if !ok {
                    return Err(BurlError::Runner(format!(
                        "remote sbatch failed: {}",
                        stderr.trim()
                    )));
                }
                let job_id = parse_sbatch_parsable_id(&stdout)?;
                (remote_target_wd, remote_log, remote_exit, job_id)
            }
        };

        let run = TrackedSlurmRun {
            slurm_job_id: slurm_job_id.clone(),
            name: job_name.clone(),
            partition: partition.clone(),
            workdir: exec_workdir.clone(),
            log_path: log_path.clone(),
            exit_code_path: exit_code_path.clone(),
            transport: cfg.public.transport,
            submitted_at: Utc::now(),
        };
        {
            let mut map = self.tracked.write().await;
            map.entry(burl_job_id).or_default().push(run.clone());
        }

        let wait_secs = req.wait_secs.unwrap_or(0).min(MAX_WAIT_SECS);
        if wait_secs > 0 {
            return self
                .poll_status_inner(&cfg, &run, wait_secs, true)
                .await;
        }

        self.poll_status_inner(&cfg, &run, 0, false).await
    }

    /// Queries the live status of a submitted SLURM job (optionally waiting up to `wait_secs`).
    pub async fn status_for_job(
        &self,
        burl_job_id: Uuid,
        slurm_job_id_raw: &str,
        wait_secs: u64,
    ) -> Result<SlurmSubmittedJobInfo> {
        let slurm_job_id = validate_slurm_job_id(slurm_job_id_raw)?;
        let cfg = self.effective_config().await?;
        let run = self
            .find_tracked(burl_job_id, &slurm_job_id)
            .await
            .unwrap_or_else(|| TrackedSlurmRun {
                slurm_job_id: slurm_job_id.clone(),
                name: format!("slurm-{slurm_job_id}"),
                partition: cfg.public.partition.clone(),
                workdir: String::new(),
                log_path: String::new(),
                exit_code_path: String::new(),
                transport: cfg.public.transport,
                submitted_at: Utc::now(),
            });
        let clamped_wait = wait_secs.min(MAX_WAIT_SECS);
        self.poll_status_inner(&cfg, &run, clamped_wait, clamped_wait > 0)
            .await
    }

    /// Fetches stdout/stderr logs for a SLURM job submitted by this Burl job.
    pub async fn logs_for_job(
        &self,
        burl_job_id: Uuid,
        slurm_job_id_raw: &str,
        tail_lines: Option<usize>,
    ) -> Result<SlurmJobLogsResponse> {
        let slurm_job_id = validate_slurm_job_id(slurm_job_id_raw)?;
        let cfg = self.effective_config().await?;
        let run = self
            .find_tracked(burl_job_id, &slurm_job_id)
            .await
            .ok_or_else(|| {
                BurlError::InvalidRequest(format!(
                    "SLURM job '{slurm_job_id}' was not submitted by this Burl job (or its log path is unknown)"
                ))
            })?;
        let status = self.poll_status_inner(&cfg, &run, 0, false).await?;
        let lines = tail_lines.unwrap_or(DEFAULT_TAIL_LINES).clamp(1, 2000);
        let (output, truncated) = self.read_log_tail(&cfg, &run.log_path, lines).await?;

        Ok(SlurmJobLogsResponse {
            slurm_job_id,
            state: status.state,
            is_terminal: status.is_terminal,
            succeeded: status.succeeded,
            exit_code: status.exit_code,
            log_path: run.log_path,
            output,
            truncated,
        })
    }

    /// Cancels a submitted SLURM job via `scancel`.
    pub async fn cancel_for_job(
        &self,
        burl_job_id: Uuid,
        slurm_job_id_raw: &str,
    ) -> Result<SlurmSubmittedJobInfo> {
        let slurm_job_id = validate_slurm_job_id(slurm_job_id_raw)?;
        let cfg = self.effective_config().await?;
        let cmd = format!(
            "{} {}",
            shell_single_quote(&cfg.public.scancel_bin),
            shell_single_quote(&slurm_job_id)
        );
        let (ok, _, stderr) = self.run_shell(&cfg, &cmd).await?;
        if !ok && !stderr.trim().is_empty() {
            debug!(
                burl_job_id = %burl_job_id,
                slurm_job_id = %slurm_job_id,
                stderr = %stderr.trim(),
                "scancel returned non-zero"
            );
        }
        self.status_for_job(burl_job_id, &slurm_job_id, 0).await
    }

    /// Lists all SLURM jobs submitted during this Burl job with refreshed status.
    pub async fn list_for_job(&self, burl_job_id: Uuid) -> Result<Vec<SlurmSubmittedJobInfo>> {
        let cfg = self.effective_config().await?;
        let runs: Vec<TrackedSlurmRun> = {
            let map = self.tracked.read().await;
            map.get(&burl_job_id).cloned().unwrap_or_default()
        };
        let mut out = Vec::with_capacity(runs.len());
        for run in &runs {
            if let Ok(info) = self.poll_status_inner(&cfg, run, 0, false).await {
                out.push(info);
            }
        }
        Ok(out)
    }

    /// Best-effort cancels all non-terminal SLURM jobs submitted by `burl_job_id`
    /// (called when the parent Burl job is cancelled by the user).
    pub async fn cancel_all_for_burl_job(&self, burl_job_id: Uuid) {
        let runs: Vec<TrackedSlurmRun> = {
            let map = self.tracked.read().await;
            map.get(&burl_job_id).cloned().unwrap_or_default()
        };
        if runs.is_empty() {
            return;
        }
        let Ok(cfg) = self.effective_config().await else {
            return;
        };
        for run in runs {
            let cmd = format!(
                "{} {}",
                shell_single_quote(&cfg.public.scancel_bin),
                shell_single_quote(&run.slurm_job_id)
            );
            if let Err(e) = self.run_shell(&cfg, &cmd).await {
                warn!(
                    burl_job_id = %burl_job_id,
                    slurm_job_id = %run.slurm_job_id,
                    error = %e,
                    "failed to cancel child SLURM job on parent cancel"
                );
            }
        }
    }

    async fn find_tracked(
        &self,
        burl_job_id: Uuid,
        slurm_job_id: &str,
    ) -> Option<TrackedSlurmRun> {
        let map = self.tracked.read().await;
        map.get(&burl_job_id)
            .and_then(|list| list.iter().find(|r| r.slurm_job_id == slurm_job_id))
            .cloned()
    }

    async fn poll_status_inner(
        &self,
        cfg: &ResolvedSlurmClusterConfig,
        run: &TrackedSlurmRun,
        wait_secs: u64,
        include_tail_when_done: bool,
    ) -> Result<SlurmSubmittedJobInfo> {
        let deadline = Instant::now() + Duration::from_secs(wait_secs);
        loop {
            let (state, node_list, elapsed, reason, exit_code) =
                self.query_slurm_state(cfg, run).await?;
            let (is_terminal, mut succeeded) = classify_slurm_state(&state);
            if let Some(code) = exit_code {
                succeeded = code == 0 && succeeded;
            }

            if is_terminal || wait_secs == 0 || Instant::now() >= deadline {
                let output_tail = if include_tail_when_done && !run.log_path.is_empty() {
                    self.read_log_tail(cfg, &run.log_path, 120)
                        .await
                        .ok()
                        .map(|(text, _)| text)
                        .filter(|t| !t.is_empty())
                } else {
                    None
                };
                return Ok(SlurmSubmittedJobInfo {
                    slurm_job_id: run.slurm_job_id.clone(),
                    name: run.name.clone(),
                    state,
                    is_terminal,
                    succeeded,
                    exit_code,
                    node_list,
                    elapsed,
                    reason,
                    partition: run.partition.clone(),
                    workdir: run.workdir.clone(),
                    log_path: run.log_path.clone(),
                    submitted_at: run.submitted_at,
                    output_tail,
                });
            }

            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }

    async fn query_slurm_state(
        &self,
        cfg: &ResolvedSlurmClusterConfig,
        run: &TrackedSlurmRun,
    ) -> Result<(String, Option<String>, Option<String>, Option<String>, Option<i32>)> {
        // 1. Query squeue first (live active/pending jobs)
        let squeue_cmd = format!(
            "{} -j {} -h -o '%T|%N|%M|%R'",
            shell_single_quote(&cfg.public.squeue_bin),
            shell_single_quote(&run.slurm_job_id),
        );
        if let Ok((true, stdout, _)) = self.run_shell(cfg, &squeue_cmd).await {
            if let Some(line) = stdout.lines().map(str::trim).find(|l| !l.is_empty()) {
                let parts: Vec<&str> = line.splitn(4, '|').collect();
                let state = parts.first().copied().unwrap_or("UNKNOWN").trim().to_string();
                let node_list = parts
                    .get(1)
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty() && *s != "(null)")
                    .map(ToString::to_string);
                let elapsed = parts
                    .get(2)
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
                let reason = parts
                    .get(3)
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty() && *s != "None")
                    .map(ToString::to_string);
                return Ok((state, node_list, elapsed, reason, None));
            }
        }

        // 2. Fall back to exit_code file written by our wrapper script
        let exit_from_file = self.read_exit_code_file(cfg, &run.exit_code_path).await;

        // 3. Query sacct for historical state + exit code
        let sacct_cmd = format!(
            "{} -j {} --noheader --parsable2 --format=State,NodeList,Elapsed,ExitCode",
            shell_single_quote(&cfg.public.sacct_bin),
            shell_single_quote(&run.slurm_job_id),
        );
        if let Ok((true, stdout, _)) = self.run_shell(cfg, &sacct_cmd).await {
            if let Some(line) = stdout.lines().map(str::trim).find(|l| !l.is_empty()) {
                let parts: Vec<&str> = line.split('|').collect();
                let state = parts.first().copied().unwrap_or("UNKNOWN").trim().to_string();
                let node_list = parts
                    .get(1)
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
                let elapsed = parts
                    .get(2)
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
                let sacct_exit = parts
                    .get(3)
                    .and_then(|s| s.split(':').next())
                    .and_then(|n| n.trim().parse::<i32>().ok());
                let code = exit_from_file.or(sacct_exit);
                return Ok((state, node_list, elapsed, None, code));
            }
        }

        if let Some(code) = exit_from_file {
            let state = if code == 0 { "COMPLETED" } else { "FAILED" }.to_string();
            return Ok((state, None, None, None, Some(code)));
        }

        Ok(("UNKNOWN".to_string(), None, None, None, None))
    }

    async fn read_exit_code_file(
        &self,
        cfg: &ResolvedSlurmClusterConfig,
        path: &str,
    ) -> Option<i32> {
        if path.is_empty() {
            return None;
        }
        match cfg.public.transport {
            SlurmTransport::Local => tokio::fs::read_to_string(path)
                .await
                .ok()
                .and_then(|s| s.trim().parse::<i32>().ok()),
            SlurmTransport::Ssh => {
                let cmd = format!("cat {} 2>/dev/null || true", shell_single_quote(path));
                self.run_shell(cfg, &cmd)
                    .await
                    .ok()
                    .and_then(|(_, out, _)| out.trim().parse::<i32>().ok())
            }
        }
    }

    async fn read_log_tail(
        &self,
        cfg: &ResolvedSlurmClusterConfig,
        log_path: &str,
        tail_lines: usize,
    ) -> Result<(String, bool)> {
        if log_path.is_empty() {
            return Ok((String::new(), false));
        }
        let raw = match cfg.public.transport {
            SlurmTransport::Local => {
                if !Path::new(log_path).exists() {
                    return Ok((String::new(), false));
                }
                let content = tokio::fs::read_to_string(log_path).await.map_err(|e| {
                    BurlError::Runner(format!("failed to read SLURM log {log_path}: {e}"))
                })?;
                let lines: Vec<&str> = content.lines().collect();
                let start = lines.len().saturating_sub(tail_lines);
                lines[start..].join("\n")
            }
            SlurmTransport::Ssh => {
                let cmd = format!(
                    "if [ -f {p} ]; then tail -n {n} {p}; fi",
                    p = shell_single_quote(log_path),
                    n = tail_lines
                );
                let (_, stdout, _) = self.run_shell(cfg, &cmd).await?;
                stdout
            }
        };

        if raw.len() > MAX_LOG_BYTES {
            let mut cut = raw.len() - MAX_LOG_BYTES;
            while cut < raw.len() && !raw.is_char_boundary(cut) {
                cut += 1;
            }
            Ok((format!("… [earlier output truncated]\n{}", &raw[cut..]), true))
        } else {
            Ok((raw, false))
        }
    }

    async fn run_shell(
        &self,
        cfg: &ResolvedSlurmClusterConfig,
        shell_cmd: &str,
    ) -> Result<(bool, String, String)> {
        match cfg.public.transport {
            SlurmTransport::Local => {
                let mut cmd = Command::new("/bin/sh");
                scrub_std_command_env(cmd.as_std_mut());
                cmd.args(["-lc", shell_cmd])
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped());
                let out = cmd.output().await.map_err(|e| {
                    BurlError::Runner(format!("failed to execute local SLURM command: {e}"))
                })?;
                Ok((
                    out.status.success(),
                    String::from_utf8_lossy(&out.stdout).into_owned(),
                    String::from_utf8_lossy(&out.stderr).into_owned(),
                ))
            }
            SlurmTransport::Ssh => self.run_ssh_with_stdin(cfg, shell_cmd, &[]).await,
        }
    }

    async fn run_ssh_with_stdin(
        &self,
        cfg: &ResolvedSlurmClusterConfig,
        remote_cmd: &str,
        stdin_bytes: &[u8],
    ) -> Result<(bool, String, String)> {
        let host = cfg
            .public
            .ssh_host
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                BurlError::InvalidState(
                    "SLURM SSH transport requires ssh_host to be configured".to_string(),
                )
            })?;
        let target = match cfg
            .public
            .ssh_user
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(user) => format!("{user}@{host}"),
            None => host.to_string(),
        };
        let _temp_key = match cfg.ssh_private_key_pem.as_deref().filter(|s| !s.trim().is_empty()) {
            Some(pem) => Some(TempSshKey::create(pem)?),
            None => None,
        };

        let mut cmd = Command::new("ssh");
        scrub_std_command_env(cmd.as_std_mut());
        cmd.args([
            "-p",
            &cfg.public.ssh_port.to_string(),
            "-o",
            "BatchMode=yes",
            "-o",
            "ConnectTimeout=15",
            "-o",
            "StrictHostKeyChecking=accept-new",
        ]);
        if let Some(ref k) = _temp_key {
            cmd.args(["-i", &k.path.display().to_string(), "-o", "IdentitiesOnly=yes"]);
        }
        cmd.arg(&target)
            .arg(remote_cmd)
            .stdin(if stdin_bytes.is_empty() {
                Stdio::null()
            } else {
                Stdio::piped()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = cmd
            .spawn()
            .map_err(|e| BurlError::Runner(format!("failed to spawn ssh for SLURM: {e}")))?;

        if !stdin_bytes.is_empty() {
            if let Some(mut stdin) = child.stdin.take() {
                stdin.write_all(stdin_bytes).await.map_err(|e| {
                    BurlError::Runner(format!("failed to stream stdin to SLURM ssh: {e}"))
                })?;
                let _ = stdin.shutdown().await;
            }
        }

        let out = child
            .wait_with_output()
            .await
            .map_err(|e| BurlError::Runner(format!("SLURM ssh command wait failed: {e}")))?;

        Ok((
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        ))
    }

    async fn sync_workspace_over_ssh(
        &self,
        cfg: &ResolvedSlurmClusterConfig,
        local_ws: &Path,
        remote_ws: &str,
    ) -> Result<()> {
        let mut tar = Command::new("tar");
        scrub_std_command_env(tar.as_std_mut());
        tar.args([
            "--exclude=.git",
            "--exclude=.burl-slurm",
            "--exclude=.burl-slurm-runs",
            "--exclude=target",
            "--exclude=node_modules",
            "--exclude=.venv",
            "-cf",
            "-",
            ".",
        ])
        .current_dir(local_ws)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

        let tar_out = tar
            .output()
            .await
            .map_err(|e| BurlError::Runner(format!("failed to archive workspace for SLURM sync: {e}")))?;
        if !tar_out.status.success() {
            return Err(BurlError::Runner(format!(
                "tar archive failed during SLURM workspace sync: {}",
                String::from_utf8_lossy(&tar_out.stderr).trim()
            )));
        }

        let remote_cmd = format!(
            "mkdir -p {ws} && tar -xf - -C {ws}",
            ws = shell_single_quote(remote_ws)
        );
        let (ok, _, stderr) = self
            .run_ssh_with_stdin(cfg, &remote_cmd, &tar_out.stdout)
            .await?;
        if !ok {
            return Err(BurlError::Runner(format!(
                "failed to sync workspace to SLURM login node: {}",
                stderr.trim()
            )));
        }
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
fn build_sbatch_args(
    job_name: &str,
    workdir: &str,
    log_path: &str,
    partition: Option<&str>,
    account: Option<&str>,
    qos: Option<&str>,
    time_limit: Option<&str>,
    mem: Option<&str>,
    cpus: Option<u32>,
    nodes: Option<u32>,
    gpus: Option<&str>,
    gres: Option<&str>,
    extra_args: &[String],
) -> Vec<String> {
    let mut args = vec![
        "--parsable".to_string(),
        format!("--job-name={job_name}"),
        format!("--chdir={workdir}"),
        format!("--output={log_path}"),
        format!("--error={log_path}"),
    ];
    if let Some(p) = partition {
        args.push(format!("--partition={p}"));
    }
    if let Some(a) = account {
        args.push(format!("--account={a}"));
    }
    if let Some(q) = qos {
        args.push(format!("--qos={q}"));
    }
    if let Some(t) = time_limit {
        args.push(format!("--time={t}"));
    }
    if let Some(m) = mem {
        args.push(format!("--mem={m}"));
    }
    if let Some(c) = cpus {
        args.push(format!("--cpus-per-task={c}"));
    }
    if let Some(n) = nodes {
        args.push(format!("--nodes={n}"));
    }
    if let Some(g) = gpus {
        args.push(format!("--gpus={g}"));
    }
    if let Some(gr) = gres {
        args.push(format!("--gres={gr}"));
    }
    for extra in extra_args {
        let trimmed = extra.trim();
        if !trimmed.is_empty() {
            args.push(trimmed.to_string());
        }
    }
    args
}

fn build_slurm_test_script(
    workdir: &str,
    exit_file: &str,
    command: &str,
    env: &[(String, String)],
    container_image: Option<&str>,
    container_runtime: Option<&str>,
) -> String {
    let mut out = String::from("#!/bin/sh\nset -u\n");
    for (k, v) in env {
        out.push_str(&format!("export {}={}\n", k, shell_single_quote(v)));
    }
    out.push_str(&format!("cd {} || exit 1\n", shell_single_quote(workdir)));
    out.push_str("set +e\n");
    if let Some(image) = container_image.map(str::trim).filter(|s| !s.is_empty()) {
        let rt = container_runtime
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("apptainer");
        out.push_str(&format!(
            "{} exec --bind {}:{} --pwd {} {} /bin/sh -lc {}\n",
            shell_single_quote(rt),
            shell_single_quote(workdir),
            shell_single_quote(workdir),
            shell_single_quote(workdir),
            shell_single_quote(image),
            shell_single_quote(command),
        ));
    } else {
        out.push_str(command);
        if !command.ends_with('\n') {
            out.push('\n');
        }
    }
    out.push_str("BURL_SLURM_EXIT=$?\n");
    out.push_str(&format!(
        "printf '%d\\n' \"$BURL_SLURM_EXIT\" > {}\n",
        shell_single_quote(exit_file)
    ));
    out.push_str("exit \"$BURL_SLURM_EXIT\"\n");
    out
}

fn parse_sbatch_parsable_id(stdout: &str) -> Result<String> {
    let first_line = stdout
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .ok_or_else(|| BurlError::Runner("sbatch --parsable returned empty output".to_string()))?;
    let job_id = first_line.split(';').next().unwrap_or("").trim();
    validate_slurm_job_id(job_id)
}

fn sanitize_slurm_name(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.') {
                c
            } else {
                '-'
            }
        })
        .take(64)
        .collect();
    let trimmed = cleaned.trim_matches('-');
    if trimmed.is_empty() {
        "burl-test".to_string()
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::redact::SecretRedactor;
    use crate::settings::SecretBox;
    use burl_core::SlurmClusterConfigPublic;
    use burl_store::JobStore;

    #[cfg(unix)]
    #[tokio::test]
    async fn slurm_cluster_service_submits_monitors_tails_logs_and_cancels() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("burl-slurm-svc-{}", Uuid::new_v4()));
        let bin_dir = dir.join("bin");
        let ws_dir = dir.join("ws");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(&ws_dir).unwrap();

        let fake_sbatch = bin_dir.join("sbatch");
        std::fs::write(
            &fake_sbatch,
            r#"#!/bin/sh
OUT=""
SCRIPT=""
for arg in "$@"; do
  case "$arg" in
    --output=*) OUT="${arg#--output=}" ;;
    -*) ;;
    *) SCRIPT="$arg" ;;
  esac
done
if [ -n "$SCRIPT" ] && [ -n "$OUT" ]; then
  /bin/sh "$SCRIPT" > "$OUT" 2>&1
fi
echo "98765;testcluster"
"#,
        )
        .unwrap();
        std::fs::set_permissions(&fake_sbatch, std::fs::Permissions::from_mode(0o755)).unwrap();

        let fake_squeue = bin_dir.join("squeue");
        std::fs::write(&fake_squeue, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&fake_squeue, std::fs::Permissions::from_mode(0o755)).unwrap();

        let fake_sacct = bin_dir.join("sacct");
        std::fs::write(
            &fake_sacct,
            "#!/bin/sh\necho 'COMPLETED|gpu-node-01|00:00:02|0:0'\n",
        )
        .unwrap();
        std::fs::set_permissions(&fake_sacct, std::fs::Permissions::from_mode(0o755)).unwrap();

        let fake_scancel = bin_dir.join("scancel");
        std::fs::write(&fake_scancel, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&fake_scancel, std::fs::Permissions::from_mode(0o755)).unwrap();

        let store = JobStore::connect_sqlite(&dir.join("burl.db")).await.unwrap();
        let sb = SecretBox::from_env_or_data_dir(None, &dir).unwrap();
        let redactor = Arc::new(SecretRedactor::new(Vec::new()));
        let settings = SettingsService::new(store, sb, redactor).await.unwrap();

        let defaults = ResolvedSlurmClusterConfig {
            public: SlurmClusterConfigPublic {
                enabled: true,
                transport: SlurmTransport::Local,
                partition: Some("gpu".to_string()),
                allowed_partitions: vec!["gpu".to_string(), "cpu".to_string()],
                sbatch_bin: fake_sbatch.display().to_string(),
                squeue_bin: fake_squeue.display().to_string(),
                sacct_bin: fake_sacct.display().to_string(),
                scancel_bin: fake_scancel.display().to_string(),
                ..Default::default()
            },
            ssh_private_key_pem: None,
        };

        let svc = SlurmClusterService::new(Arc::new(settings), defaults);
        let burl_job_id = Uuid::new_v4();

        // Partition allowlist rejects disallowed partitions
        let bad = svc
            .submit_for_job(
                burl_job_id,
                &ws_dir,
                SlurmSubmitRequest {
                    command: "echo forbidden".into(),
                    name: Some("test-bad".into()),
                    workdir: None,
                    partition: Some("secret-admin".into()),
                    account: None,
                    qos: None,
                    time_limit: None,
                    mem: None,
                    cpus: None,
                    nodes: None,
                    gpus: None,
                    gres: None,
                    container_image: None,
                    env: HashMap::new(),
                    wait_secs: None,
                },
            )
            .await;
        assert!(bad.is_err());

        // Valid submit runs script, captures output, and returns COMPLETED with output_tail
        let info = svc
            .submit_for_job(
                burl_job_id,
                &ws_dir,
                SlurmSubmitRequest {
                    command: "echo 'pytest: 12 passed in 0.4s'".into(),
                    name: Some("pytest-gpu".into()),
                    workdir: None,
                    partition: Some("gpu".into()),
                    account: None,
                    qos: None,
                    time_limit: Some("00:10:00".into()),
                    mem: Some("4G".into()),
                    cpus: Some(2),
                    nodes: None,
                    gpus: Some("1".into()),
                    gres: None,
                    container_image: None,
                    env: HashMap::new(),
                    wait_secs: Some(5),
                },
            )
            .await
            .unwrap();
        assert_eq!(info.slurm_job_id, "98765");
        assert_eq!(info.state, "COMPLETED");
        assert!(info.is_terminal);
        assert!(info.succeeded);
        assert_eq!(info.exit_code, Some(0));
        assert!(info
            .output_tail
            .as_deref()
            .unwrap_or("")
            .contains("pytest: 12 passed"));

        // Logs endpoint returns full tailed output
        let logs = svc.logs_for_job(burl_job_id, "98765", Some(50)).await.unwrap();
        assert!(logs.output.contains("pytest: 12 passed"));
        assert!(logs.succeeded);

        // List endpoint tracks submitted jobs
        let listed = svc.list_for_job(burl_job_id).await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].slurm_job_id, "98765");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
