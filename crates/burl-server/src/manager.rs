use crate::audit::{
    reconcile_remote_git_changes, reconcile_workspace_git_changes, AuditService,
    CliEventAuditTracker, TrackedAuditEntry,
};
use crate::metrics::Metrics;
use crate::notify::Notifier;
use crate::provider_auth::ProviderAuthService;
use crate::pty::PtyManager;
use crate::redact::SecretRedactor;
use crate::repos;
use crate::scheduler::{AcquireOutcome, FairJobScheduler, JobOwner};
use crate::settings::{ResolvedRuntimePlugin, SettingsService};
use crate::workspace;
use burl_agent::control::{AgentControl, ApprovalDecision, ApprovalRequest};
use burl_agent::native::{detect_native_routing, NativeRuntimeUpdate};
use burl_agent::worker_protocol::ServerToWorker;
use burl_core::{
    constant_time_eq, sha256_hex, utc_month_start, validate_git_ref_name, validate_model_name,
    ActorContext, AgentKind, ApprovalDecisionRequest, ApprovalOutcome, BurlError, ComparisonDetail,
    ComparisonVariantSpec, ComparisonVariantSummary, CreateComparisonRequest, CreateJobRequest,
    DashboardEvent, DataLayout, EventPayload, Job, JobComparison, JobEvent, JobQueueLimitsConfig,
    JobQueueStatus, JobRunner, JobStatus, JobVisibility, LaunchSpec, ManagedPathOwner,
    MonthlySpendStatus, NewCommandRun, NewFileChange, NoticeLevel, PolicyAction, PolicyDecision,
    PolicyEngine, PromoteWinnerRequest, RecoveredJobState, RemoteTerminal, Result, ResumeJobRequest,
    RewindJobRequest, RunSpec, RunningProcess, RuntimePluginProtocol, SteerJobRequest,
    TurnCheckpointInfo, WorkspaceHandle,
};
use burl_runner_container::ContainerRunner;
use burl_runner_k8s::workspace_subpath_for_job;
use burl_runner_local::LocalWorktreeRunner;
use burl_store::{
    ControlCommand, DashboardNotifyKind, JobStore, NewTurnCheckpoint, StoreNotification,
};
use chrono::Utc;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{broadcast, mpsc, oneshot, watch, Mutex, RwLock};
use tokio_util::sync::CancellationToken;
use tracing::{debug, error, info, warn};
use uuid::Uuid;

const JOB_CHANNEL_CAPACITY: usize = 2048;
const DASHBOARD_CHANNEL_CAPACITY: usize = 512;

/// Resolved workspace access target for file browsing, editing, and git operations.
#[derive(Debug, Clone)]
pub enum WorkspaceTarget {
    /// Directly accessible directory on the control-plane filesystem (local worktree or shared K8s RWX PVC).
    Local(PathBuf),
    /// Remote execution inside a running agent container (e.g. Kubernetes `pods/exec`).
    RemoteExec(Uuid),
}

pub struct JobManagerConfig {
    pub runner_name: &'static str,
    pub local_runner: Option<Arc<LocalWorktreeRunner>>,
    pub container_runner: Option<Arc<ContainerRunner>>,
    pub k8s_pvc_mount_path: Option<PathBuf>,
    pub default_repo_path: PathBuf,
    pub repos_dir: PathBuf,
    pub projects_dir: PathBuf,
    pub layout: Arc<DataLayout>,
    pub multi_user_mode: bool,
    pub default_visibility: JobVisibility,
    pub ephemeral_job_home: bool,
    pub disable_host_lsp: bool,
    pub allowed_repo_roots: Vec<PathBuf>,
    pub settings: Arc<SettingsService>,
    pub provider_auth: Arc<ProviderAuthService>,
    pub max_concurrent_jobs: usize,
    pub max_concurrent_jobs_per_user: Option<usize>,
    pub max_queued_jobs_per_user: Option<usize>,
    pub default_max_turns: Option<u32>,
    pub default_max_cost_usd: Option<f64>,
    pub audit: Arc<AuditService>,
    pub max_job_age: Option<Duration>,
    pub max_audit_age: Option<Duration>,
    pub max_jobs: Option<usize>,
    pub metrics: Arc<Metrics>,
    pub control_plane_url: String,
    pub local_control_plane_url: String,
    pub worker_tls: crate::tls::ClientTlsOptions,
    pub node_fleet: Option<Arc<crate::nodes::NodeFleet>>,
    pub slurm_cluster: Arc<crate::slurm_cluster::SlurmClusterService>,
}

/// Active channels handed to the Axum `/api/v1/worker/jobs/{id}/bridge` WebSocket handler
/// after authenticating a headless `burl worker` connection.
pub struct WorkerBridgeAttached {
    pub init: ServerToWorker,
    pub update_tx: mpsc::Sender<NativeRuntimeUpdate>,
    pub approval_tx: mpsc::Sender<ApprovalRequest>,
    pub server_cmd_rx: mpsc::Receiver<ServerToWorker>,
    pub finished_tx: oneshot::Sender<std::result::Result<(), String>>,
}

struct WorkerSessionEntry {
    token_hash: String,
    pending: Option<WorkerBridgeAttached>,
}

struct CustomShellAuditCtx {
    command: String,
    working_dir: String,
    started_at: chrono::DateTime<Utc>,
    event_seq: Option<i64>,
    approval_outcome: ApprovalOutcome,
    decision: PolicyDecision,
}

struct ActiveControl {
    cancel: CancellationToken,
    pause_tx: watch::Sender<bool>,
    steer_tx: mpsc::Sender<String>,
}

pub struct JobManager {
    store: JobStore,
    runner: Arc<dyn JobRunner>,
    local_runner: Option<Arc<LocalWorktreeRunner>>,
    container_runner: Option<Arc<ContainerRunner>>,
    runner_name: &'static str,
    k8s_pvc_mount_path: Option<PathBuf>,
    pty: Arc<PtyManager>,
    notifier: Notifier,
    redactor: Arc<SecretRedactor>,
    audit: Arc<AuditService>,
    metrics: Arc<Metrics>,
    default_repo_path: PathBuf,
    repos_dir: PathBuf,
    projects_dir: PathBuf,
    layout: Arc<DataLayout>,
    multi_user_mode: bool,
    default_visibility: JobVisibility,
    ephemeral_job_home: bool,
    disable_host_lsp: bool,
    allowed_repo_roots: Vec<PathBuf>,
    settings: Arc<SettingsService>,
    provider_auth: Arc<ProviderAuthService>,
    scheduler: Arc<FairJobScheduler>,
    default_max_turns: Option<u32>,
    default_max_cost_usd: Option<f64>,
    max_job_age: Option<Duration>,
    max_audit_age: Option<Duration>,
    max_jobs: Option<usize>,
    job_channels: RwLock<HashMap<Uuid, broadcast::Sender<JobEvent>>>,
    dashboard_tx: broadcast::Sender<DashboardEvent>,
    cancelled_jobs: RwLock<HashSet<Uuid>>,
    queued_cancels: RwLock<HashMap<Uuid, CancellationToken>>,
    active_controls: RwLock<HashMap<Uuid, ActiveControl>>,
    pending_approvals: RwLock<HashMap<(Uuid, String), oneshot::Sender<ApprovalDecision>>>,
    workspaces: RwLock<HashMap<Uuid, WorkspaceHandle>>,
    control_plane_url: String,
    local_control_plane_url: String,
    worker_tls: crate::tls::ClientTlsOptions,
    worker_sessions: RwLock<HashMap<Uuid, WorkerSessionEntry>>,
    spend_limit_lock: Mutex<()>,
    auto_spawn_lock: Mutex<()>,
    self_weak: std::sync::Weak<Self>,
    node_fleet: Option<Arc<crate::nodes::NodeFleet>>,
    slurm_cluster: Arc<crate::slurm_cluster::SlurmClusterService>,
}

impl JobManager {
    pub fn new(
        store: JobStore,
        runner: Arc<dyn JobRunner>,
        pty: Arc<PtyManager>,
        notifier: Notifier,
        redactor: Arc<SecretRedactor>,
        config: JobManagerConfig,
    ) -> Arc<Self> {
        let (dashboard_tx, _) = broadcast::channel(DASHBOARD_CHANNEL_CAPACITY);
        let scheduler = FairJobScheduler::new(
            config.max_concurrent_jobs,
            config.max_concurrent_jobs_per_user,
            config.max_queued_jobs_per_user,
        );

        let allowed_repo_roots = config
            .allowed_repo_roots
            .into_iter()
            .map(|p| std::fs::canonicalize(&p).unwrap_or(p))
            .collect();

        Arc::new_cyclic(|weak| Self {
            store,
            runner,
            local_runner: config.local_runner,
            container_runner: config.container_runner,
            runner_name: config.runner_name,
            k8s_pvc_mount_path: config.k8s_pvc_mount_path,
            pty,
            notifier,
            redactor,
            audit: config.audit,
            metrics: config.metrics,
            default_repo_path: config.default_repo_path,
            repos_dir: config.repos_dir,
            projects_dir: config.projects_dir,
            layout: config.layout,
            multi_user_mode: config.multi_user_mode,
            default_visibility: config.default_visibility,
            ephemeral_job_home: config.ephemeral_job_home,
            disable_host_lsp: config.disable_host_lsp,
            allowed_repo_roots,
            settings: config.settings,
            provider_auth: config.provider_auth,
            scheduler,
            default_max_turns: config.default_max_turns.filter(|&t| t > 0),
            default_max_cost_usd: config.default_max_cost_usd.filter(|&c| c > 0.0),
            max_job_age: config.max_job_age.filter(|d| !d.is_zero()),
            max_audit_age: config.max_audit_age.filter(|d| !d.is_zero()),
            max_jobs: config.max_jobs.filter(|&n| n > 0),
            job_channels: RwLock::new(HashMap::new()),
            dashboard_tx,
            cancelled_jobs: RwLock::new(HashSet::new()),
            queued_cancels: RwLock::new(HashMap::new()),
            active_controls: RwLock::new(HashMap::new()),
            pending_approvals: RwLock::new(HashMap::new()),
            workspaces: RwLock::new(HashMap::new()),
            control_plane_url: config.control_plane_url.trim_end_matches('/').to_string(),
            local_control_plane_url: config
                .local_control_plane_url
                .trim_end_matches('/')
                .to_string(),
            worker_tls: config.worker_tls,
            worker_sessions: RwLock::new(HashMap::new()),
            spend_limit_lock: Mutex::new(()),
            auto_spawn_lock: Mutex::new(()),
            self_weak: weak.clone(),
            node_fleet: config.node_fleet,
            slurm_cluster: config.slurm_cluster,
        })
    }

    /// Reconciles active cluster/runner jobs on startup:
    /// - Re-attaches log and exit monitors to still-running Kubernetes Pods.
    /// - Transitions Pods that already finished while the server was down to `Succeeded`/`Failed`.
    /// - Marks stale orphaned active jobs as `Interrupted` (with a 60s grace window in cluster mode
    ///   so rolling restarts never clobber jobs freshly queued on peer replicas).
    pub async fn reconcile_on_startup(self: &Arc<Self>) -> Result<()> {
        let recovered = match self.runner.reconcile().await {
            Ok(list) => list,
            Err(e) => {
                self.metrics.inc_runner_error();
                warn!(error = %e, "startup runner reconciliation failed");
                Vec::new()
            }
        };

        if let Some(ref fleet) = self.node_fleet {
            fleet.attach_scheduler(Arc::clone(&self.scheduler)).await;
        }

        let mut keep_active_ids = Vec::new();
        for rec in recovered {
            let Ok(Some(job)) = self.store.get_job(rec.job_id).await else {
                continue;
            };
            if job.status.is_terminal() {
                continue;
            }

            match rec.state {
                RecoveredJobState::Running => {
                    keep_active_ids.push(rec.job_id);
                    match self.runner.attach_running(rec.job_id).await {
                        Ok(Some(running)) => {
                            let owner = self.resolve_job_owner(&job, None).await;
                            let permit = self
                                .scheduler
                                .acquire_reattached_permit(job.queue.as_deref(), owner);
                            let mgr = Arc::clone(self);
                            let job_clone = job.clone();
                            tokio::spawn(async move {
                                let _reattached_permit = permit;
                                let allow_repo_local = mgr
                                    .allow_repo_local_for_user(job_clone.created_by)
                                    .await;
                                mgr.consume_running_process(
                                    &job_clone,
                                    running,
                                    None,
                                    allow_repo_local,
                                )
                                .await;
                                mgr.evict_finished_job_memory(job_clone.id).await;
                            });
                        }
                        Ok(None) => {
                            debug!(job_id = %rec.job_id, "runner returned no attach handle for running job");
                        }
                        Err(e) => {
                            self.metrics.inc_runner_error();
                            warn!(job_id = %rec.job_id, error = %e, "failed to re-attach monitor to running pod");
                        }
                    }
                }
                RecoveredJobState::Succeeded { exit_code } => {
                    keep_active_ids.push(rec.job_id);
                    let _ = self
                        .transition_status(
                            rec.job_id,
                            Some(job.status),
                            JobStatus::Succeeded,
                            Some("Reconciled completed cluster pod on startup".to_string()),
                            exit_code.or(Some(0)),
                            None,
                        )
                        .await;
                }
                RecoveredJobState::Failed { exit_code, message } => {
                    keep_active_ids.push(rec.job_id);
                    let msg = message.unwrap_or_else(|| {
                        match exit_code {
                            Some(c) => format!("Cluster pod exited with code {c} while control plane was offline"),
                            None => "Cluster pod failed while control plane was offline".to_string(),
                        }
                    });
                    let _ = self
                        .transition_status(
                            rec.job_id,
                            Some(job.status),
                            JobStatus::Failed,
                            Some(msg.clone()),
                            exit_code,
                            Some(&msg),
                        )
                        .await;
                }
            }
        }

        if !keep_active_ids.is_empty() {
            info!(
                count = keep_active_ids.len(),
                "reconciled cluster jobs on startup"
            );
        }

        // On single-node deployments, recover Queued jobs from the previous run into the
        // fair-use scheduler in FIFO `created_at` order instead of discarding the backlog.
        if !self.store.is_cluster_backed() {
            if let Ok(all_jobs) = self.store.list_jobs().await {
                let mut queued_jobs: Vec<Job> = all_jobs
                    .into_iter()
                    .filter(|j| j.status == JobStatus::Queued && !keep_active_ids.contains(&j.id))
                    .collect();
                queued_jobs.sort_by_key(|j| j.created_at);
                if !queued_jobs.is_empty() {
                    info!(
                        count = queued_jobs.len(),
                        "re-queuing persisted queued jobs from previous server run"
                    );
                    for job in queued_jobs {
                        keep_active_ids.push(job.id);
                        let owner = self.resolve_job_owner(&job, None).await;
                        if let (Some(ref fleet), Some(ref uname)) =
                            (&self.node_fleet, &owner.username)
                        {
                            fleet
                                .register_job_owner_username(job.id, uname.clone())
                                .await;
                        }
                        self.queued_cancels
                            .write()
                            .await
                            .insert(job.id, CancellationToken::new());
                        let outcome = self.scheduler.enqueue(
                            job.id,
                            job.queue.as_deref(),
                            owner.clone(),
                        );
                        let allow_repo_local =
                            self.allow_repo_local_for_user(job.created_by).await;
                        let mgr = Arc::clone(self);
                        tokio::spawn(async move {
                            mgr.execute_job(
                                job,
                                outcome,
                                None,
                                None,
                                HashMap::new(),
                                allow_repo_local,
                            )
                            .await;
                        });
                    }
                }
            }
        }

        let min_age_secs = if self.store.is_cluster_backed() || self.is_containerized_runner() {
            Some(60)
        } else {
            None
        };

        let interrupted = self
            .store
            .mark_interrupted_jobs_with_options(
                &keep_active_ids,
                min_age_secs,
                "Marked interrupted on server startup (previous process terminated)",
            )
            .await?;

        if !interrupted.is_empty() {
            warn!(
                count = interrupted.len(),
                "marked stale active jobs from previous server run as interrupted"
            );
        }

        Ok(())
    }

    /// Starts PostgreSQL `LISTEN/NOTIFY` cross-replica fan-out (events, dashboard updates, and
    /// live HITL/cancel control commands) when backed by Postgres.
    /// No-op for single-node SQLite deployments.
    pub fn start_cluster_sync(self: &Arc<Self>) {
        let Some(mut rx) = self.store.spawn_cluster_listener() else {
            return;
        };
        let mgr = Arc::clone(self);
        tokio::spawn(async move {
            while let Some(notif) = rx.recv().await {
                match notif {
                    StoreNotification::JobEvent { job_id, seq, .. } => {
                        let tx = {
                            let map = mgr.job_channels.read().await;
                            map.get(&job_id)
                                .filter(|ch| ch.receiver_count() > 0)
                                .cloned()
                        };
                        if let Some(tx) = tx {
                            match mgr.store.get_event(job_id, seq).await {
                                Ok(Some(ev)) => {
                                    let _ = tx.send(ev);
                                }
                                Ok(None) => {}
                                Err(e) => {
                                    warn!(job_id = %job_id, seq = seq, error = %e, "cluster sync get_event failed");
                                }
                            }
                        }
                    }
                    StoreNotification::Dashboard { kind, job_id, .. } => {
                        if mgr.dashboard_tx.receiver_count() == 0 {
                            continue;
                        }
                        match kind {
                            DashboardNotifyKind::JobDeleted => {
                                let _ = mgr.dashboard_tx.send(DashboardEvent::JobDeleted { job_id });
                            }
                            DashboardNotifyKind::JobCreated => {
                                if let Ok(Some(job)) = mgr.store.get_job(job_id).await {
                                    let _ =
                                        mgr.dashboard_tx.send(DashboardEvent::JobCreated { job });
                                }
                            }
                            DashboardNotifyKind::JobUpdated => {
                                if let Ok(Some(job)) = mgr.store.get_job(job_id).await {
                                    let _ =
                                        mgr.dashboard_tx.send(DashboardEvent::JobUpdated { job });
                                }
                            }
                        }
                    }
                    StoreNotification::Control { command, .. } => {
                        mgr.apply_remote_control(command).await;
                    }
                }
            }
        });
    }

    /// Applies a cross-replica control command received via PostgreSQL `burl_control_commands`
    /// if this replica owns the active job execution.
    async fn apply_remote_control(&self, command: ControlCommand) {
        match command {
            ControlCommand::Cancel { job_id } => {
                let owns_job = self.queued_cancels.read().await.contains_key(&job_id)
                    || self.active_controls.read().await.contains_key(&job_id);
                if owns_job {
                    debug!(job_id = %job_id, "applying cross-replica Cancel command");
                    self.cancelled_jobs.write().await.insert(job_id);
                    self.scheduler.cancel_queued(job_id);
        self.slurm_cluster.cancel_all_for_burl_job(job_id).await;
                    if let Some(tok) = self.queued_cancels.read().await.get(&job_id) {
                        tok.cancel();
                    }
                    if let Some(ctrl) = self.active_controls.read().await.get(&job_id) {
                        ctrl.cancel.cancel();
                    }
                    let _ = self.runner.cancel(job_id).await;
                }
            }
            ControlCommand::Pause { job_id } => {
                if let Some(ctrl) = self.active_controls.read().await.get(&job_id) {
                    debug!(job_id = %job_id, "applying cross-replica Pause command");
                    let _ = ctrl.pause_tx.send(true);
                }
            }
            ControlCommand::Unpause { job_id } => {
                if let Some(ctrl) = self.active_controls.read().await.get(&job_id) {
                    debug!(job_id = %job_id, "applying cross-replica Unpause command");
                    let _ = ctrl.pause_tx.send(false);
                }
            }
            ControlCommand::Steer { job_id, message, .. } => {
                let tx = self
                    .active_controls
                    .read()
                    .await
                    .get(&job_id)
                    .map(|c| c.steer_tx.clone());
                if let Some(tx) = tx {
                    debug!(job_id = %job_id, "applying cross-replica Steer command");
                    let _ = tx.send(message).await;
                }
            }
            ControlCommand::ResolveApproval {
                job_id,
                request_id,
                approved,
                note,
                ..
            } => {
                let sender = {
                    let mut map = self.pending_approvals.write().await;
                    map.remove(&(job_id, request_id))
                };
                if let Some(sender) = sender {
                    debug!(job_id = %job_id, approved, "applying cross-replica ResolveApproval command");
                    let _ = sender.send(ApprovalDecision { approved, note });
                }
            }
            ControlCommand::JobLimitsUpdated => {
                match self.settings.get_job_limits().await {
                    Ok(limits) => {
                        debug!("applying cross-replica JobLimitsUpdated command");
                        self.apply_job_limits(limits);
                    }
                    Err(e) => {
                        warn!(error = %e, "failed reloading job_limits on cross-replica update");
                    }
                }
            }
            ControlCommand::RunnerNodeUpdated { node_id } => {
                if let Some(ref fleet) = self.node_fleet {
                    if let Ok(Some(node)) = self.store.get_runner_node(node_id).await {
                        debug!(node_id = %node_id, "applying cross-replica RunnerNodeUpdated command");
                        fleet.sync_node_config(&node).await;
                    }
                }
            }
            ControlCommand::RunnerNodeDeleted { node_id } => {
                if let Some(ref fleet) = self.node_fleet {
                    debug!(node_id = %node_id, "applying cross-replica RunnerNodeDeleted command");
                    fleet.disconnect_node(node_id).await;
                }
            }
        }
    }

    /// Runs retention pruning for expired terminal jobs and orphaned local worktree garbage collection.
    /// Returns `(jobs_pruned, worktrees_pruned)`.
    pub async fn run_retention_and_gc(&self) -> (usize, usize) {
        let mut jobs_pruned = 0usize;

        if self.max_job_age.is_some() || self.max_jobs.is_some() {
            let cutoff = self
                .max_job_age
                .and_then(|d| chrono::Duration::from_std(d).ok())
                .map(|d| Utc::now() - d);
            match self
                .store
                .list_expired_terminal_jobs(cutoff, self.max_jobs)
                .await
            {
                Ok(expired) => {
                    for job in expired {
                        match self.delete_job(job.id).await {
                            Ok(()) => {
                                jobs_pruned += 1;
                            }
                            Err(e) => {
                                warn!(job_id = %job.id, error = %e, "retention GC failed to delete expired job");
                            }
                        }
                    }
                }
                Err(e) => {
                    warn!(error = %e, "retention GC failed to list expired jobs");
                }
            }
        }

        if jobs_pruned > 0 {
            self.metrics.add_gc_jobs_pruned(jobs_pruned as u64);
            info!(jobs_pruned, "retention GC pruned expired terminal jobs");
        }

        let mut worktrees_pruned = 0usize;
        if self.local_runner.is_some() || self.container_runner.is_some() {
            match self.store.list_jobs().await {
                Ok(jobs) => {
                    let known: HashSet<Uuid> = jobs.into_iter().map(|j| j.id).collect();
                    if let Some(container_runner) = &self.container_runner {
                        let containers_pruned =
                            container_runner.gc_orphaned_containers(&known).await;
                        if containers_pruned > 0 {
                            info!(containers_pruned, "GC pruned orphaned containers");
                        }
                    }
                    if let Some(local_runner) = &self.local_runner {
                        worktrees_pruned = local_runner.gc_orphaned_worktrees(&known).await;
                        if worktrees_pruned > 0 {
                            self.metrics
                                .add_gc_worktrees_pruned(worktrees_pruned as u64);
                            info!(worktrees_pruned, "GC pruned orphaned local worktrees");
                        }
                    }
                }
                Err(e) => {
                    warn!(error = %e, "orphan worktree/container GC failed to list known jobs");
                }
            }
        }

        if let Some(audit_age) = self.max_audit_age {
            if let Some(cutoff) = chrono::Duration::from_std(audit_age)
                .ok()
                .map(|d| Utc::now() - d)
            {
                match self.store.prune_audit_records_before(cutoff).await {
                    Ok(pruned) if pruned > 0 => {
                        info!(
                            records_pruned = pruned,
                            "audit retention GC pruned expired audit records"
                        );
                    }
                    Ok(_) => {}
                    Err(e) => {
                        warn!(error = %e, "audit retention GC failed");
                    }
                }
            }
        }

        match self.store.prune_expired_sessions(Utc::now()).await {
            Ok(pruned) if pruned > 0 => {
                debug!(sessions_pruned = pruned, "GC pruned expired auth sessions");
            }
            _ => {}
        }

        (jobs_pruned, worktrees_pruned)
    }

    /// Graceful server shutdown: cancels queued jobs, stops local child processes and marks local
    /// active jobs interrupted, while leaving Kubernetes Pods running for startup reconciliation.
    pub async fn shutdown(&self) {
        // Cancel any jobs waiting in the local concurrency queue
        let queued: Vec<CancellationToken> = {
            let map = self.queued_cancels.read().await;
            map.values().cloned().collect()
        };
        for tok in queued {
            tok.cancel();
        }

        if self.is_containerized_runner() {
            info!(
                runner = self.runner_name,
                "containerized runner mode: leaving active agent containers/Pods running for startup reconciliation"
            );
            return;
        }

        // Cancel local active agents (Native/ACP) and local child processes
        let active_ids: Vec<Uuid> = {
            let map = self.active_controls.read().await;
            for ctrl in map.values() {
                ctrl.cancel.cancel();
            }
            map.keys().copied().collect()
        };
        for job_id in &active_ids {
            let _ = self.runner.cancel(*job_id).await;
        }

        if let Ok(jobs) = self.store.list_jobs().await {
            for job in jobs.into_iter().filter(|j| j.status.is_active()) {
                let _ = self.runner.cancel(job.id).await;
            }
        }

        if !self.store.is_cluster_backed() {
            let _ = self
                .store
                .mark_interrupted_jobs_with_options(
                    &[],
                    None,
                    "Interrupted by graceful server shutdown",
                )
                .await;
        }
    }

    /// Opens a runner-native remote terminal (e.g. Kubernetes `pods/exec`) if supported by the
    /// configured runner. Returns `Ok(None)` when local host PTYs should be used instead.
    pub async fn open_remote_terminal(
        &self,
        job_id: Uuid,
        cols: u16,
        rows: u16,
    ) -> Result<Option<RemoteTerminal>> {
        let _ = self
            .store
            .get_job(job_id)
            .await?
            .ok_or(BurlError::JobNotFound(job_id))?;
        self.runner.open_terminal(job_id, cols, rows).await
    }

    pub fn store(&self) -> &JobStore {
        &self.store
    }

    pub fn runner(&self) -> &Arc<dyn JobRunner> {
        &self.runner
    }

    pub fn runner_name(&self) -> &'static str {
        self.runner_name
    }

    pub fn is_containerized_runner(&self) -> bool {
        matches!(self.runner_name, "k8s-pod" | "container" | "docker" | "podman")
    }

    pub fn local_sandbox_active(&self) -> bool {
        self.runner_name == "local-worktree"
            && self
                .local_runner
                .as_ref()
                .is_some_and(|r| r.sandbox_active())
    }

    pub fn local_sandbox_kind(&self) -> &'static str {
        if self.runner_name == "local-worktree" {
            self.local_runner
                .as_ref()
                .map(|r| r.sandbox_kind())
                .unwrap_or("none")
        } else {
            "none"
        }
    }

    /// Ensures and returns the virtual home directory for `user_id` (or `shared/home` when `None`).
    pub fn resolve_user_home_dir(&self, user_id: Option<Uuid>) -> Result<PathBuf> {
        match user_id {
            Some(uid) => self.layout.ensure_user_home(uid),
            None => {
                let d = self.layout.shared_home_dir();
                burl_core::ensure_private_dir(&d)?;
                burl_core::prepare_home_subdirs(&d)?;
                Ok(d)
            }
        }
    }

    /// Populates runner-internal virtual home env directives when persistent homes are enabled.
    pub fn inject_user_home_env(&self, user_id: Option<Uuid>, env: &mut HashMap<String, String>) {
        if self.ephemeral_job_home {
            return;
        }
        if let Ok(home_dir) = self.resolve_user_home_dir(user_id) {
            env.insert(
                "BURL_USER_HOME_DIR".to_string(),
                home_dir.display().to_string(),
            );
            env.insert(
                "BURL_USER_HOME_SUBPATH".to_string(),
                DataLayout::home_subpath_for_user(user_id),
            );
        }
    }

    /// Prepares an optional `bwrap` sandbox wrapper for an LSP language server.
    /// In multi-user mode (or when `--disable-host-lsp` is set), refuses unsandboxed host LSP spawns.
    pub fn prepare_sandboxed_lsp(
        &self,
        actor: &ActorContext,
        workspace_dir: &Path,
        cmd_spec: &crate::lsp::ResolvedLspCommand,
    ) -> Result<Option<(String, Vec<String>)>> {
        if self.local_sandbox_active() {
            if let Some(ref lr) = self.local_runner {
                let home_dir = if self.ephemeral_job_home {
                    let eph = self
                        .layout
                        .worktrees_dir()
                        .join(".sandbox-homes")
                        .join(format!("lsp-{}", Uuid::new_v4()));
                    burl_core::ensure_private_dir(&eph)?;
                    eph
                } else {
                    self.resolve_user_home_dir(actor.user_id)?
                };
                let launch = LaunchSpec {
                    program: cmd_spec.program.display().to_string(),
                    args: cmd_spec.args.clone(),
                    env: HashMap::new(),
                    cwd: workspace_dir.to_path_buf(),
                };
                if let Some(wrapped) =
                    lr.wrap_workspace_command(workspace_dir, &home_dir, &launch, false)?
                {
                    return Ok(Some(wrapped));
                }
            }
        }
        if self.disable_host_lsp || self.multi_user_mode {
            return Err(BurlError::Forbidden(
                "unsandboxed host LSP servers are disabled in multi-user mode; enable local Bubblewrap (`bwrap`) sandboxing to use LSP"
                    .to_string(),
            ));
        }
        Ok(None)
    }

    /// Wraps a home-only command (such as an interactive provider CLI login PTY) inside `bwrap`
    /// when local sandboxing is active.
    pub fn wrap_home_only_command(
        &self,
        home_dir: &Path,
        program: &str,
        args: &[String],
        interactive_pty: bool,
    ) -> Result<Option<(String, Vec<String>)>> {
        if !self.local_sandbox_active() {
            return Ok(None);
        }
        let Some(ref lr) = self.local_runner else {
            return Ok(None);
        };
        lr.wrap_home_only_command(home_dir, program, args, interactive_pty)
    }

    /// If local Bubblewrap sandboxing is active, returns `(bwrap_bin, bwrap_args)` wrapping an
    /// interactive shell for `job_id` so the Web IDE Terminal tab runs inside the job's namespace.
    pub async fn sandbox_wrap_shell_for_job(
        &self,
        job_id: Uuid,
        cwd: &Path,
    ) -> Result<Option<(String, Vec<String>)>> {
        if !self.local_sandbox_active() {
            return Ok(None);
        }
        let Some(ref lr) = self.local_runner else {
            return Ok(None);
        };
        let job = self.store.get_job(job_id).await?;
        let handle = {
            let ws_map = self.workspaces.read().await;
            ws_map.get(&job_id).cloned()
        };
        let handle = match handle {
            Some(h) => h,
            None => WorkspaceHandle {
                job_id,
                path: cwd.to_path_buf(),
                repo_root: job.as_ref().map(|j| PathBuf::from(&j.repo_path)),
                base_branch: job.as_ref().and_then(|j| j.base_branch.clone()),
                branch: job.as_ref().and_then(|j| j.worktree_branch.clone()),
                is_worktree: cwd.join(".git").is_file(),
                note: None,
            },
        };
        let shell = std::env::var("SHELL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "/bin/sh".to_string());
        let mut env = HashMap::new();
        self.inject_user_home_env(job.as_ref().and_then(|j| j.created_by), &mut env);
        let launch = LaunchSpec {
            program: shell,
            args: Vec::new(),
            env,
            cwd: cwd.to_path_buf(),
        };
        lr.wrap_command_for_job(&handle, &launch, true)
    }

    pub fn notifier(&self) -> &Notifier {
        &self.notifier
    }

    /// Startup-time CLI default repository/workspace path (before any runtime override).
    pub fn startup_default_repo_path(&self) -> &Path {
        &self.default_repo_path
    }

    /// Effective default repository/workspace path for new jobs: the runtime-configured
    /// workspace location takes precedence over the startup-time CLI default, falling back
    /// safely if the configured path no longer exists or violates allowed roots.
    pub async fn effective_default_repo_path(&self) -> PathBuf {
        let configured = match self.settings.get_workspace_location().await {
            Ok(c) => c
                .default_workspace
                .map(PathBuf::from)
                .filter(|p| !p.as_os_str().is_empty()),
            Err(e) => {
                warn!(error = %e, "failed reading workspace_location setting; falling back to startup default");
                None
            }
        };
        if let Some(path) = configured {
            if !path.is_dir() {
                warn!(
                    path = %path.display(),
                    fallback = %self.default_repo_path.display(),
                    "configured workspace location does not exist or is not a directory; falling back to startup default"
                );
                return self.default_repo_path.clone();
            }
            if let Err(e) = self.verify_allowed_repo_path(&path) {
                warn!(
                    path = %path.display(),
                    error = %e,
                    fallback = %self.default_repo_path.display(),
                    "configured workspace location is no longer within allowed roots; falling back to startup default"
                );
                return self.default_repo_path.clone();
            }
            return path;
        }
        self.default_repo_path.clone()
    }

    pub fn repos_dir(&self) -> &PathBuf {
        &self.repos_dir
    }

    pub fn projects_dir(&self) -> &PathBuf {
        &self.projects_dir
    }

    pub async fn is_remote_node_job(&self, job_id: Uuid) -> bool {
        if self.runner_name == "nodes" {
            return true;
        }
        if let Some(ref fleet) = self.node_fleet {
            if fleet.is_job_assigned(job_id).await {
                return true;
            }
        }
        false
    }

    pub fn supports_ephemeral_container_exec(&self) -> bool {
        (self.runner_name == "k8s-pod" && self.k8s_pvc_mount_path.is_some())
            || self.container_runner.is_some()
            || self
                .local_runner
                .as_ref()
                .is_some_and(|r| r.container_cli_available())
    }

    pub async fn supports_ephemeral_container_exec_for_job(&self, job_id: Uuid) -> bool {
        if let Some(ref fleet) = self.node_fleet {
            if fleet.is_job_assigned(job_id).await {
                return fleet.assigned_node_has_container_cli(job_id).await;
            }
        }
        self.supports_ephemeral_container_exec()
    }

    /// Returns the control-plane base URL that a job's processes should dial.
    ///
    /// Jobs running directly on this control-plane host (`local` runner, including
    /// Bubblewrap-sandboxed `burl worker` processes) share the host network namespace
    /// and dial `local_control_plane_url` (e.g. `http://127.0.0.1:3080`) directly,
    /// avoiding unnecessary hairpinning through an external reverse proxy or
    /// self-signed TLS certificate. Containerized, Kubernetes, and remote compute
    /// node jobs dial `control_plane_url`.
    pub async fn control_plane_url_for_job(&self, job_id: Uuid) -> String {
        let is_remote_node = match &self.node_fleet {
            Some(fleet) => fleet.is_job_assigned(job_id).await,
            None => false,
        };
        if !is_remote_node && !self.is_containerized_runner() && self.local_runner.is_some() {
            self.local_control_plane_url.clone()
        } else {
            self.control_plane_url.clone()
        }
    }

    fn inject_worker_tls_env(&self, env: &mut HashMap<String, String>) {
        if self.worker_tls.insecure && !env.contains_key("BURL_TLS_INSECURE") {
            env.insert("BURL_TLS_INSECURE".to_string(), "true".to_string());
        }
        if let Some(ca_path) = self.worker_tls.ca_cert.as_deref() {
            if !env.contains_key("BURL_CA_CERT") {
                env.insert(
                    "BURL_CA_CERT".to_string(),
                    ca_path.display().to_string(),
                );
            }
        }
    }

    pub async fn inject_container_exec_env(&self, job_id: Uuid, env: &mut HashMap<String, String>) {
        if self.supports_ephemeral_container_exec_for_job(job_id).await {
            let exec_token = self.settings.derive_job_exec_token(job_id);
            let control_url = self.control_plane_url_for_job(job_id).await;
            env.insert("BURL_CONTROL_PLANE_URL".to_string(), control_url);
            env.insert("BURL_JOB_ID".to_string(), job_id.to_string());
            env.insert("BURL_JOB_EXEC_TOKEN".to_string(), exec_token);
            env.insert("BURL_CONTAINER_EXEC_ENABLED".to_string(), "1".to_string());
            env.insert(
                "BURL_TOOLCHAIN_HINT".to_string(),
                "Run builds/tests in ephemeral toolchain pods mounted on /workspace via: burl container-run --image rust|python|gcc|node|go|<oci-image> -- <command>"
                    .to_string(),
            );
            self.inject_worker_tls_env(env);
        }
    }

    /// Injects job-scoped auto-spawn environment variables when the job has `auto_spawn_jobs`
    /// enabled and has not yet reached its maximum spawn recursion depth.
    pub async fn inject_job_spawn_env(&self, job: &Job, env: &mut HashMap<String, String>) {
        if !job.auto_spawn_jobs {
            return;
        }
        let cfg = self
            .settings
            .get_auto_spawn_config()
            .await
            .unwrap_or_default();
        let max_depth = cfg.effective_max_depth(job.auto_spawn_max_depth);
        if job.spawn_depth >= max_depth {
            return;
        }
        let max_children = cfg.effective_max_children(job.auto_spawn_max_children);
        let spawn_token = self.settings.derive_job_spawn_token(job.id);
        let control_url = self.control_plane_url_for_job(job.id).await;
        env.insert("BURL_CONTROL_PLANE_URL".to_string(), control_url);
        env.insert("BURL_JOB_ID".to_string(), job.id.to_string());
        env.insert("BURL_JOB_SPAWN_TOKEN".to_string(), spawn_token);
        env.insert("BURL_AUTO_SPAWN_ENABLED".to_string(), "1".to_string());
        env.insert(
            "BURL_AUTO_SPAWN_REMAINING_DEPTH".to_string(),
            (max_depth - job.spawn_depth).to_string(),
        );
        env.insert(
            "BURL_AUTO_SPAWN_MAX_CHILDREN".to_string(),
            max_children.to_string(),
        );
        env.insert(
            "BURL_SPAWN_JOB_HINT".to_string(),
            "Auto-Create Jobs is enabled: spawn independent follow-up or parallel child jobs via `burl spawn-job --title \"...\" --prompt \"...\"` (or the `spawn_job` tool)."
                .to_string(),
        );
        self.inject_worker_tls_env(env);
    }

    /// Injects job-scoped SLURM cluster connector env vars when SLURM submission is enabled.
    pub async fn inject_slurm_tools_env(&self, job_id: Uuid, env: &mut HashMap<String, String>) {
        if !self.slurm_cluster.is_enabled().await {
            return;
        }
        let slurm_token = self.settings.derive_job_slurm_token(job_id);
        let control_url = self.control_plane_url_for_job(job_id).await;
        env.insert("BURL_CONTROL_PLANE_URL".to_string(), control_url);
        env.insert("BURL_JOB_ID".to_string(), job_id.to_string());
        env.insert("BURL_JOB_SLURM_TOKEN".to_string(), slurm_token);
        env.insert("BURL_SLURM_TOOLS_ENABLED".to_string(), "1".to_string());
        env.insert(
            "BURL_SLURM_HINT".to_string(),
            "SLURM cluster submission is enabled: submit, monitor, inspect logs, and cancel cluster test jobs via `burl slurm submit|status|logs|cancel|list` (or `slurm_submit`/`slurm_status`/`slurm_logs`/`slurm_cancel` tools)."
                .to_string(),
        );
        self.inject_worker_tls_env(env);
    }

    async fn verify_active_slurm_job(
        &self,
        job_id: Uuid,
        raw_token: &str,
    ) -> Result<Job> {
        if !self.settings.verify_job_slurm_token(job_id, raw_token) {
            return Err(BurlError::Unauthorized(
                "invalid job SLURM token".to_string(),
            ));
        }
        let job = self
            .store
            .get_job(job_id)
            .await?
            .ok_or(BurlError::JobNotFound(job_id))?;
        if !job.status.is_active() {
            return Err(BurlError::InvalidState(format!(
                "job '{job_id}' is no longer active (status: {})",
                job.status
            )));
        }
        Ok(job)
    }

    pub async fn slurm_submit_for_job(
        &self,
        job_id: Uuid,
        raw_token: &str,
        req: burl_core::SlurmSubmitRequest,
    ) -> Result<burl_core::SlurmSubmittedJobInfo> {
        let job = self.verify_active_slurm_job(job_id, raw_token).await?;
        let policy = self.settings.policy_engine().await;
        let decision = policy.evaluate_command(&req.command);
        if decision.action == PolicyAction::Deny {
            let reason = if decision.reason.trim().is_empty() {
                "blocked by policy".to_string()
            } else {
                decision.reason
            };
            return Err(BurlError::Forbidden(format!(
                "SLURM job command denied by policy: {reason}"
            )));
        }

        let ws_dir = match self.resolve_job_workspace_target(job_id).await? {
            WorkspaceTarget::Local(p) => p,
            WorkspaceTarget::RemoteExec(_) => {
                return Err(BurlError::InvalidState(
                    "SLURM cluster submission requires a control-plane accessible workspace (local, container, SLURM, or K8s shared RWX PVC)".to_string(),
                ));
            }
        };

        let started_at = Utc::now();
        let cmd_preview: String = req.command.trim().chars().take(160).collect();
        let info = self
            .slurm_cluster
            .submit_for_job(job_id, &ws_dir, req)
            .await?;
        let finished_at = Utc::now();

        let _ = self
            .emit_event(
                job_id,
                EventPayload::SystemNotice {
                    level: NoticeLevel::Info,
                    message: format!(
                        "[slurm] Submitted job {} ({}) — state: {} — cmd: {}",
                        info.slurm_job_id, info.name, info.state, cmd_preview
                    ),
                },
            )
            .await;

        let _ = self
            .audit
            .record_command(NewCommandRun {
                job_id,
                job_title: job.title.clone(),
                repo_path: job.repo_path.clone(),
                agent: job.agent,
                turn: Some(job.turns),
                event_seq: None,
                tool_call_id: Some(format!("slurm-{}", info.slurm_job_id)),
                tool_name: "slurm_submit".to_string(),
                command: format!("[slurm:{}] {}", info.slurm_job_id, cmd_preview),
                working_dir: Some(info.workdir.clone()),
                started_at,
                finished_at: Some(finished_at),
                duration_ms: Some((finished_at - started_at).num_milliseconds().max(0)),
                exit_code: info.exit_code,
                output_excerpt: info.output_tail.clone(),
                approval_outcome: ApprovalOutcome::Auto,
                policy_rule: decision.rule_name,
                policy_action: Some(decision.action),
                actor_id: job.created_by,
                actor_name: job.created_by_name.clone(),
            })
            .await;

        Ok(info)
    }

    pub async fn slurm_status_for_job(
        &self,
        job_id: Uuid,
        raw_token: &str,
        slurm_job_id: &str,
        wait_secs: u64,
    ) -> Result<burl_core::SlurmSubmittedJobInfo> {
        let _ = self.verify_active_slurm_job(job_id, raw_token).await?;
        self.slurm_cluster
            .status_for_job(job_id, slurm_job_id, wait_secs)
            .await
    }

    pub async fn slurm_logs_for_job(
        &self,
        job_id: Uuid,
        raw_token: &str,
        slurm_job_id: &str,
        tail_lines: Option<usize>,
    ) -> Result<burl_core::SlurmJobLogsResponse> {
        let _ = self.verify_active_slurm_job(job_id, raw_token).await?;
        self.slurm_cluster
            .logs_for_job(job_id, slurm_job_id, tail_lines)
            .await
    }

    pub async fn slurm_cancel_for_job(
        &self,
        job_id: Uuid,
        raw_token: &str,
        slurm_job_id: &str,
    ) -> Result<burl_core::SlurmSubmittedJobInfo> {
        let _ = self.verify_active_slurm_job(job_id, raw_token).await?;
        let info = self
            .slurm_cluster
            .cancel_for_job(job_id, slurm_job_id)
            .await?;
        let _ = self
            .emit_event(
                job_id,
                EventPayload::SystemNotice {
                    level: NoticeLevel::Warn,
                    message: format!(
                        "[slurm] Cancelled SLURM job {} (state: {})",
                        info.slurm_job_id, info.state
                    ),
                },
            )
            .await;
        Ok(info)
    }

    pub async fn slurm_list_for_job(
        &self,
        job_id: Uuid,
        raw_token: &str,
    ) -> Result<Vec<burl_core::SlurmSubmittedJobInfo>> {
        let _ = self.verify_active_slurm_job(job_id, raw_token).await?;
        self.slurm_cluster.list_for_job(job_id).await
    }

    async fn resolve_actor_for_job_owner(&self, job: &Job) -> Result<ActorContext> {
        if let Some(uid) = job.created_by {
            let user = self.store.get_user(uid).await?.ok_or_else(|| {
                BurlError::Forbidden(format!(
                    "parent job owner '{uid}' no longer exists; refusing to auto-spawn"
                ))
            })?;
            if user.disabled {
                return Err(BurlError::Forbidden(format!(
                    "parent job owner '{}' is disabled; refusing to auto-spawn",
                    user.username
                )));
            }
            if !user.role.can_create_jobs() {
                return Err(BurlError::Forbidden(format!(
                    "parent job owner '{}' lacks permission to create jobs",
                    user.username
                )));
            }
            Ok(ActorContext::from_user(
                &user,
                burl_core::AuthMethod::SessionCookie,
            ))
        } else {
            Ok(ActorContext::synthetic_admin(burl_core::AuthMethod::Loopback))
        }
    }

    /// Spawns a follow-up or parallel child job on behalf of an active parent job.
    /// Authenticated via `BURL_JOB_SPAWN_TOKEN` and bounded by `auto_spawn_max_depth` and
    /// `auto_spawn_max_children` (clamped by server-wide hard caps).
    pub async fn spawn_child_job_for_job(
        self: &Arc<Self>,
        parent_job_id: Uuid,
        raw_token: &str,
        req: burl_core::SpawnChildJobRequest,
    ) -> Result<burl_core::SpawnChildJobResponse> {
        if !self.settings.verify_job_spawn_token(parent_job_id, raw_token) {
            return Err(BurlError::Unauthorized(
                "invalid job spawn token".to_string(),
            ));
        }

        let _spawn_guard = self.auto_spawn_lock.lock().await;

        let parent = self
            .store
            .get_job(parent_job_id)
            .await?
            .ok_or(BurlError::JobNotFound(parent_job_id))?;
        if !parent.status.is_active() {
            return Err(BurlError::InvalidState(format!(
                "parent job '{parent_job_id}' is no longer active (status: {})",
                parent.status
            )));
        }
        if !parent.auto_spawn_jobs {
            return Err(BurlError::Forbidden(
                "auto-create jobs is not enabled for this job".to_string(),
            ));
        }

        let prompt_trimmed = req.prompt.trim();
        if prompt_trimmed.is_empty() {
            return Err(BurlError::InvalidRequest(
                "spawn_job prompt cannot be empty".to_string(),
            ));
        }

        let cfg = self.settings.get_auto_spawn_config().await?;
        let max_depth = cfg.effective_max_depth(parent.auto_spawn_max_depth);
        let max_children = cfg.effective_max_children(parent.auto_spawn_max_children);

        if parent.spawn_depth >= max_depth {
            return Err(BurlError::InvalidState(format!(
                "auto-spawn depth limit reached ({}/{max_depth}); cannot spawn further child jobs",
                parent.spawn_depth
            )));
        }

        let existing_children = self.store.count_child_jobs(parent_job_id).await? as u32;
        if existing_children >= max_children {
            return Err(BurlError::InvalidState(format!(
                "auto-spawn child limit reached ({existing_children}/{max_children}) for parent job {parent_job_id}"
            )));
        }

        let actor = self.resolve_actor_for_job_owner(&parent).await?;
        let child_agent = req.agent.unwrap_or(parent.agent);
        if child_agent == AgentKind::CustomShell && !actor.role.can_manage_system() {
            return Err(BurlError::Forbidden(
                "cannot spawn custom-shell child job without Admin or Operator role".to_string(),
            ));
        }

        let child_title = req
            .title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| derive_title(prompt_trimmed));

        let root_id = self.resolve_auto_spawn_root_job_id(&parent).await;
        let auto_branch_name = format!("burl/auto-{}", &root_id.to_string()[..8]);
        let child_base_branch = req
            .base_branch
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| {
                if cfg.auto_commit_to_branch
                    && local_git_branch_exists(Path::new(&parent.repo_path), &auto_branch_name)
                {
                    Some(auto_branch_name.clone())
                } else {
                    parent.base_branch.clone()
                }
            });

        let create_task = req.create_project_task.unwrap_or(true);
        let mut linked_task_id: Option<Uuid> = None;
        if create_task {
            if let Some(project_id) = parent.project_id {
                let priority = req
                    .priority
                    .as_deref()
                    .and_then(|s| s.parse::<burl_core::ProjectTaskPriority>().ok())
                    .unwrap_or(burl_core::ProjectTaskPriority::Medium);
                let now = Utc::now();
                let task = burl_core::ProjectTask {
                    id: Uuid::new_v4(),
                    project_id,
                    title: child_title.clone(),
                    description: prompt_trimmed.to_string(),
                    status: burl_core::ProjectTaskStatus::Todo,
                    priority,
                    labels: vec!["auto-spawned".to_string()],
                    default_agent: Some(child_agent),
                    default_model: req.model.clone().or_else(|| parent.model.clone()),
                    base_branch: child_base_branch.clone(),
                    latest_job_id: None,
                    created_by: actor.user_id,
                    created_by_name: Some(actor.display_name.clone()),
                    created_at: now,
                    updated_at: now,
                };
                if self.store.create_project_task(&task).await.is_ok() {
                    linked_task_id = Some(task.id);
                }
            }
        }

        let child_depth = parent.spawn_depth.saturating_add(1);
        let child_req = CreateJobRequest {
            title: Some(child_title.clone()),
            prompt: prompt_trimmed.to_string(),
            agent: child_agent,
            runtime_plugin_id: if child_agent == AgentKind::Plugin {
                parent.runtime_plugin_id.clone()
            } else {
                None
            },
            repo_path: Some(parent.repo_path.clone()),
            base_branch: child_base_branch,
            command_override: None,
            model: req
                .model
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .or_else(|| parent.model.clone()),
            require_approval: parent.require_approval,
            max_turns: parent.max_turns,
            max_cost_usd: parent.max_cost_usd,
            thinking_token_budget: parent.thinking_token_budget,
            orchestrator_model: parent.orchestrator_model.clone(),
            orchestrator_thinking_token_budget: parent.orchestrator_thinking_token_budget,
            system_prompt: parent.system_prompt.clone(),
            system_prompt_replace: parent.system_prompt_replace,
            visibility: Some(parent.visibility),
            project_id: parent.project_id,
            task_id: linked_task_id,
            runner_tags: req.runner_tags.unwrap_or_else(|| parent.runner_tags.clone()),
            queue: req.queue.or_else(|| parent.queue.clone()),
            auto_spawn_jobs: Some(true),
            auto_spawn_max_depth: Some(max_depth),
            auto_spawn_max_children: Some(max_children),
        };

        let spawned = self
            .create_and_start_job_internal(
                child_req,
                &actor,
                HashMap::new(),
                None,
                Some((parent_job_id, child_depth)),
            )
            .await?;

        let remaining = max_children.saturating_sub(existing_children + 1);
        let _ = self
            .emit_event(
                parent_job_id,
                EventPayload::SystemNotice {
                    level: NoticeLevel::Info,
                    message: format!(
                        "[auto-spawn] Spawned child job \"{}\" ({}, depth {}/{}, {} child slot(s) remaining)",
                        spawned.title,
                        &spawned.id.to_string()[..8],
                        child_depth,
                        max_depth,
                        remaining
                    ),
                },
            )
            .await;

        crate::auth::record_control_audit(
            &self.store,
            Some(&actor),
            "job.auto_spawned",
            Some("job"),
            Some(&spawned.id.to_string()),
            format!(
                "Job {} spawned child job '{}' (depth {}/{})",
                parent_job_id, spawned.title, child_depth, max_depth
            ),
            serde_json::json!({
                "parent_job_id": parent_job_id,
                "child_job_id": spawned.id,
                "spawn_depth": child_depth,
                "max_depth": max_depth,
                "trigger": "agent_tool",
                "task_id": linked_task_id,
            }),
            None,
        )
        .await;

        Ok(burl_core::SpawnChildJobResponse {
            job_id: spawned.id,
            title: spawned.title,
            status: spawned.status,
            spawn_depth: child_depth,
            task_id: linked_task_id,
            remaining_children: remaining,
        })
    }

    /// Walks `parent_job_id` up to the root job of an autonomous spawn tree (bounded to 20 hops).
    async fn resolve_auto_spawn_root_job_id(&self, job: &Job) -> Uuid {
        let mut current_id = job.id;
        let mut next_parent = job.parent_job_id;
        for _ in 0..20 {
            let Some(pid) = next_parent else {
                break;
            };
            current_id = pid;
            match self.store.get_job(pid).await {
                Ok(Some(p)) => next_parent = p.parent_job_id,
                _ => break,
            }
        }
        current_id
    }

    /// Auto-commits any uncommitted edits in a completed autonomous job's workspace to its branch,
    /// syncs the committed ref back to the shared autonomous branch `burl/auto-<root-short-id>`
    /// in the parent local repository (when applicable), and returns the branch name for child jobs
    /// to build upon.
    async fn auto_commit_autonomous_job(
        &self,
        job: &Job,
        actor: &ActorContext,
    ) -> Option<String> {
        let target = match self.resolve_job_workspace_target(job.id).await {
            Ok(t) => t,
            Err(e) => {
                warn!(job_id = %job.id, error = %e, "auto-commit: failed to resolve workspace");
                return None;
            }
        };
        let exec = match &target {
            WorkspaceTarget::Local(ws) => crate::workspace::WorkspaceExec::Local(ws),
            WorkspaceTarget::RemoteExec(jid) => crate::workspace::WorkspaceExec::Remote {
                runner: self.runner.as_ref(),
                job_id: *jid,
            },
        };

        let status = match crate::workspace::git_status(exec).await {
            Ok(s) if s.is_git_repo => s,
            _ => return None,
        };

        let current_branch = status
            .branch
            .clone()
            .filter(|b| !b.is_empty() && b != "HEAD")
            .or_else(|| job.worktree_branch.clone());

        let author = crate::workspace::GitAuthor {
            name: actor.display_name.clone(),
            email: actor
                .email
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| format!("{}@burl.local", actor.username)),
        };

        let mut committed_now = false;
        if !status.clean {
            let commit_msg = format!(
                "burl(auto): {} [{}]",
                job.title.trim(),
                &job.id.to_string()[..8]
            );
            match crate::workspace::git_commit(
                exec,
                &crate::workspace::GitCommitRequest {
                    message: commit_msg.clone(),
                    stage_all: true,
                },
                Some(&author),
            )
            .await
            {
                Ok(res) => {
                    committed_now = true;
                    let branch_label = current_branch.as_deref().unwrap_or("HEAD");
                    let _ = self
                        .emit_event(
                            job.id,
                            EventPayload::SystemNotice {
                                level: NoticeLevel::Info,
                                message: format!(
                                    "[auto-commit] Committed changes to branch '{branch_label}': {}",
                                    res.output.lines().next().unwrap_or(&commit_msg)
                                ),
                            },
                        )
                        .await;
                    crate::auth::record_control_audit(
                        &self.store,
                        Some(actor),
                        "job.auto_committed",
                        Some("job"),
                        Some(&job.id.to_string()),
                        format!(
                            "Auto-committed autonomous job '{}' to branch '{}'",
                            job.title, branch_label
                        ),
                        serde_json::json!({
                            "job_id": job.id,
                            "branch": branch_label,
                            "message": commit_msg,
                        }),
                        None,
                    )
                    .await;
                }
                Err(e) => {
                    let _ = self
                        .emit_event(
                            job.id,
                            EventPayload::SystemNotice {
                                level: NoticeLevel::Warn,
                                message: format!("[auto-commit] Failed to commit workspace changes: {e}"),
                            },
                        )
                        .await;
                }
            }
        }

        // Sync the committed HEAD into the parent local repository onto the shared autonomous
        // branch `burl/auto-<root-short-id>` (fast-forward only so parallel children never clobber
        // each other's commits) and the per-job branch ref (important for multi-user standalone clones).
        let root_id = self.resolve_auto_spawn_root_job_id(job).await;
        let auto_branch = format!("burl/auto-{}", &root_id.to_string()[..8]);
        if let WorkspaceTarget::Local(ws_dir) = &target {
            let repo_dir = PathBuf::from(&job.repo_path);
            if repo_dir.is_dir() && repo_dir.join(".git").exists() {
                if let Some(ref jb) = current_branch {
                    let _ = sync_branch_ref_into_local_repo(&repo_dir, ws_dir, jb, true).await;
                }
                match sync_branch_ref_into_local_repo(&repo_dir, ws_dir, &auto_branch, false).await
                {
                    Ok(true) => {
                        if committed_now {
                            let _ = self
                                .emit_event(
                                    job.id,
                                    EventPayload::SystemNotice {
                                        level: NoticeLevel::Info,
                                        message: format!(
                                            "[auto-commit] Updated shared autonomous branch '{auto_branch}' in repository."
                                        ),
                                    },
                                )
                                .await;
                        }
                        return Some(auto_branch);
                    }
                    Ok(false) => {
                        // Diverged parallel child — keep its own branch ref intact without force-pushing.
                        if let Some(ref jb) = current_branch {
                            if local_git_branch_exists(&repo_dir, jb) {
                                return Some(jb.clone());
                            }
                        }
                    }
                    Err(e) => {
                        debug!(
                            job_id = %job.id,
                            branch = %auto_branch,
                            error = %e,
                            "auto-commit: failed to sync autonomous branch ref into parent repo"
                        );
                    }
                }
            }
        }

        current_branch
    }

    /// Runs asynchronously after a job with `auto_spawn_jobs = true` succeeds:
    /// 0. Auto-commits any uncommitted changes to the job's branch (and updates `burl/auto-<root>`).
    /// 1. If the job already spawned children while running, does not duplicate work.
    /// 2. Otherwise, extracts actionable Suggested Actions and spawns them (up to child cap).
    /// 3. If no suggested actions were found and the job belongs to a Project, launches the
    ///    next highest-priority `Todo` task in that Project so the backlog keeps moving.
    fn handle_auto_spawn_on_succeeded(
        self: Arc<Self>,
        parent: Job,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        Box::pin(async move {
        if !parent.auto_spawn_jobs || parent.status != JobStatus::Succeeded {
            return;
        }
        let _spawn_guard = self.auto_spawn_lock.lock().await;

        let cfg = match self.settings.get_auto_spawn_config().await {
            Ok(c) => c,
            Err(e) => {
                warn!(job_id = %parent.id, error = %e, "auto-spawn: failed to read config");
                return;
            }
        };

        let actor = match self.resolve_actor_for_job_owner(&parent).await {
            Ok(a) => a,
            Err(e) => {
                let _ = self
                    .emit_event(
                        parent.id,
                        EventPayload::SystemNotice {
                            level: NoticeLevel::Warn,
                            message: format!("[auto-spawn] Skipped completion automation: {e}"),
                        },
                    )
                    .await;
                return;
            }
        };

        // 0. Always auto-commit completed autonomous task edits to a branch (even for leaf tasks)
        let next_base_branch = if cfg.auto_commit_to_branch {
            self.auto_commit_autonomous_job(&parent, &actor)
                .await
                .or_else(|| parent.base_branch.clone())
        } else {
            parent.base_branch.clone()
        };

        // Mark linked Project Task done once the autonomous job succeeded and committed
        if let (Some(project_id), Some(task_id)) = (parent.project_id, parent.task_id) {
            if let Ok(Some(mut task)) = self.store.get_project_task(task_id).await {
                if task.project_id == project_id
                    && task.status != burl_core::ProjectTaskStatus::Done
                {
                    task.status = burl_core::ProjectTaskStatus::Done;
                    task.updated_at = Utc::now();
                    let _ = self.store.update_project_task(&task).await;
                }
            }
        }

        let max_depth = cfg.effective_max_depth(parent.auto_spawn_max_depth);
        let max_children = cfg.effective_max_children(parent.auto_spawn_max_children);

        if parent.spawn_depth >= max_depth {
            let _ = self
                .emit_event(
                    parent.id,
                    EventPayload::SystemNotice {
                        level: NoticeLevel::Info,
                        message: format!(
                            "[auto-spawn] Reached max auto-spawn depth ({}/{}); stopping chain here.",
                            parent.spawn_depth, max_depth
                        ),
                    },
                )
                .await;
            return;
        }

        let existing_children = match self.store.count_child_jobs(parent.id).await {
            Ok(n) => n as u32,
            Err(e) => {
                warn!(job_id = %parent.id, error = %e, "auto-spawn: failed to count children");
                return;
            }
        };
        if existing_children > 0 {
            let _ = self
                .emit_event(
                    parent.id,
                    EventPayload::SystemNotice {
                        level: NoticeLevel::Info,
                        message: format!(
                            "[auto-spawn] Parent already spawned {} child job(s) during execution; skipping completion auto-spawn.",
                            existing_children
                        ),
                    },
                )
                .await;
            return;
        }

        let child_depth = parent.spawn_depth.saturating_add(1);
        let mut spawned_count: u32 = 0;

        // 1. Extract and spawn Suggested Actions from the completed job's output
        if cfg.auto_spawn_on_completion {
            if let Ok(events) = self.store.list_events_after(parent.id, 0, 5000).await {
                let actions = crate::suggested_actions::extract_suggested_actions(
                    &events,
                    max_children as usize,
                );
                for action in actions {
                    let mut linked_task_id: Option<Uuid> = None;
                    if let Some(project_id) = parent.project_id {
                        let now = Utc::now();
                        let task = burl_core::ProjectTask {
                            id: Uuid::new_v4(),
                            project_id,
                            title: action.title.clone(),
                            description: action.prompt.clone(),
                            status: burl_core::ProjectTaskStatus::Todo,
                            priority: action.priority,
                            labels: vec!["auto-spawned".to_string()],
                            default_agent: Some(parent.agent),
                            default_model: parent.model.clone(),
                            base_branch: next_base_branch.clone(),
                            latest_job_id: None,
                            created_by: actor.user_id,
                            created_by_name: Some(actor.display_name.clone()),
                            created_at: now,
                            updated_at: now,
                        };
                        if self.store.create_project_task(&task).await.is_ok() {
                            linked_task_id = Some(task.id);
                        }
                    }

                    let child_req = CreateJobRequest {
                        title: Some(action.title.clone()),
                        prompt: format!(
                            "Follow-up task auto-spawned from completed job \"{}\" ({}):\n\n{}",
                            parent.title,
                            &parent.id.to_string()[..8],
                            action.prompt
                        ),
                        agent: parent.agent,
                        runtime_plugin_id: parent.runtime_plugin_id.clone(),
                        repo_path: Some(parent.repo_path.clone()),
                        base_branch: next_base_branch.clone(),
                        command_override: None,
                        model: parent.model.clone(),
                        require_approval: parent.require_approval,
                        max_turns: parent.max_turns,
                        max_cost_usd: parent.max_cost_usd,
                        thinking_token_budget: parent.thinking_token_budget,
                        orchestrator_model: parent.orchestrator_model.clone(),
                        orchestrator_thinking_token_budget: parent
                            .orchestrator_thinking_token_budget,
                        system_prompt: parent.system_prompt.clone(),
                        system_prompt_replace: parent.system_prompt_replace,
                        visibility: Some(parent.visibility),
                        project_id: parent.project_id,
                        task_id: linked_task_id,
                        runner_tags: parent.runner_tags.clone(),
                        queue: parent.queue.clone(),
                        auto_spawn_jobs: Some(true),
                        auto_spawn_max_depth: Some(max_depth),
                        auto_spawn_max_children: Some(max_children),
                    };

                    match self
                        .create_and_start_job_internal(
                            child_req,
                            &actor,
                            HashMap::new(),
                            None,
                            Some((parent.id, child_depth)),
                        )
                        .await
                    {
                        Ok(child) => {
                            spawned_count += 1;
                            let _ = self
                                .emit_event(
                                    parent.id,
                                    EventPayload::SystemNotice {
                                        level: NoticeLevel::Info,
                                        message: format!(
                                            "[auto-spawn] Auto-launched suggested follow-up \"{}\" ({}, depth {}/{})",
                                            child.title,
                                            &child.id.to_string()[..8],
                                            child_depth,
                                            max_depth
                                        ),
                                    },
                                )
                                .await;
                            crate::auth::record_control_audit(
                                &self.store,
                                Some(&actor),
                                "job.auto_spawned",
                                Some("job"),
                                Some(&child.id.to_string()),
                                format!(
                                    "Completion auto-spawn launched '{}' from parent {}",
                                    child.title, parent.id
                                ),
                                serde_json::json!({
                                    "parent_job_id": parent.id,
                                    "child_job_id": child.id,
                                    "spawn_depth": child_depth,
                                    "trigger": "completion_suggestion",
                                    "task_id": linked_task_id,
                                }),
                                None,
                            )
                            .await;
                        }
                        Err(e) => {
                            let _ = self
                                .emit_event(
                                    parent.id,
                                    EventPayload::SystemNotice {
                                        level: NoticeLevel::Warn,
                                        message: format!(
                                            "[auto-spawn] Failed to launch suggested follow-up \"{}\": {e}",
                                            action.title
                                        ),
                                    },
                                )
                                .await;
                            break;
                        }
                    }
                }
            }
        }

        // 2. If no suggested actions were spawned and job is linked to a Project, launch next Todo task
        if spawned_count == 0 && cfg.auto_spawn_next_project_task {
            if let Some(project_id) = parent.project_id {
                if let Ok(tasks) = self.store.list_project_tasks(project_id).await {
                    let priority_rank = |p: burl_core::ProjectTaskPriority| -> u8 {
                        match p {
                            burl_core::ProjectTaskPriority::Urgent => 0,
                            burl_core::ProjectTaskPriority::High => 1,
                            burl_core::ProjectTaskPriority::Medium => 2,
                            burl_core::ProjectTaskPriority::Low => 3,
                        }
                    };
                    let mut todo_tasks: Vec<_> = tasks
                        .into_iter()
                        .filter(|t| {
                            t.status == burl_core::ProjectTaskStatus::Todo
                                && Some(t.id) != parent.task_id
                        })
                        .collect();
                    todo_tasks.sort_by(|a, b| {
                        priority_rank(a.priority)
                            .cmp(&priority_rank(b.priority))
                            .then_with(|| a.created_at.cmp(&b.created_at))
                    });

                    if let Some(next_task) = todo_tasks.into_iter().next() {
                        let task_prompt = if next_task.description.trim().is_empty() {
                            next_task.title.clone()
                        } else {
                            format!("{}\n\n{}", next_task.title, next_task.description.trim())
                        };
                        let child_req = CreateJobRequest {
                            title: Some(next_task.title.clone()),
                            prompt: task_prompt,
                            agent: next_task.default_agent.unwrap_or(parent.agent),
                            runtime_plugin_id: parent.runtime_plugin_id.clone(),
                            repo_path: Some(parent.repo_path.clone()),
                            base_branch: next_base_branch
                                .clone()
                                .or_else(|| next_task.base_branch.clone())
                                .or_else(|| parent.base_branch.clone()),
                            command_override: None,
                            model: next_task
                                .default_model
                                .clone()
                                .or_else(|| parent.model.clone()),
                            require_approval: parent.require_approval,
                            max_turns: parent.max_turns,
                            max_cost_usd: parent.max_cost_usd,
                            thinking_token_budget: parent.thinking_token_budget,
                            orchestrator_model: parent.orchestrator_model.clone(),
                            orchestrator_thinking_token_budget: parent
                                .orchestrator_thinking_token_budget,
                            system_prompt: parent.system_prompt.clone(),
                            system_prompt_replace: parent.system_prompt_replace,
                            visibility: Some(parent.visibility),
                            project_id: Some(project_id),
                            task_id: Some(next_task.id),
                            runner_tags: parent.runner_tags.clone(),
                            queue: parent.queue.clone(),
                            auto_spawn_jobs: Some(true),
                            auto_spawn_max_depth: Some(max_depth),
                            auto_spawn_max_children: Some(max_children),
                        };

                        match self
                            .create_and_start_job_internal(
                                child_req,
                                &actor,
                                HashMap::new(),
                                None,
                                Some((parent.id, child_depth)),
                            )
                            .await
                        {
                            Ok(child) => {
                                let _ = self
                                    .emit_event(
                                        parent.id,
                                        EventPayload::SystemNotice {
                                            level: NoticeLevel::Info,
                                            message: format!(
                                                "[auto-spawn] Auto-launched next Project task \"{}\" ({}, depth {}/{})",
                                                child.title,
                                                &child.id.to_string()[..8],
                                                child_depth,
                                                max_depth
                                            ),
                                        },
                                    )
                                    .await;
                                crate::auth::record_control_audit(
                                    &self.store,
                                    Some(&actor),
                                    "job.auto_spawned",
                                    Some("job"),
                                    Some(&child.id.to_string()),
                                    format!(
                                        "Completion auto-spawn launched next project task '{}' from parent {}",
                                        child.title, parent.id
                                    ),
                                    serde_json::json!({
                                        "parent_job_id": parent.id,
                                        "child_job_id": child.id,
                                        "spawn_depth": child_depth,
                                        "trigger": "next_project_task",
                                        "task_id": next_task.id,
                                    }),
                                    None,
                                )
                                .await;
                            }
                            Err(e) => {
                                let _ = self
                                    .emit_event(
                                        parent.id,
                                        EventPayload::SystemNotice {
                                            level: NoticeLevel::Warn,
                                            message: format!(
                                                "[auto-spawn] Failed to launch next Project task \"{}\": {e}",
                                                next_task.title
                                            ),
                                        },
                                    )
                                    .await;
                            }
                        }
                    }
                }
            }
        }
        })
    }

    /// Executes an ephemeral build/test container/Pod on behalf of an active job.
    /// Authenticated via a job-scoped HMAC token (valid across all HA replicas while the job is active),
    /// policy-checked, audited in `job_command_runs`, and surfaced on the job timeline.
    #[allow(clippy::too_many_arguments)]
    pub async fn execute_ephemeral_container_for_job(
        &self,
        job_id: Uuid,
        raw_token: &str,
        image_input: &str,
        command: &str,
        workdir: Option<String>,
        env: HashMap<String, String>,
        timeout_secs: Option<u64>,
        cpu_limit: Option<String>,
        memory_limit: Option<String>,
    ) -> Result<burl_core::ContainerExecResult> {
        if !self.settings.verify_job_exec_token(job_id, raw_token) {
            return Err(BurlError::Unauthorized(
                "invalid job container-exec token".to_string(),
            ));
        }
        let job = self
            .store
            .get_job(job_id)
            .await?
            .ok_or(BurlError::JobNotFound(job_id))?;
        if !job.status.is_active() {
            return Err(BurlError::InvalidState(format!(
                "job '{job_id}' is no longer active (status: {})",
                job.status
            )));
        }

        let cmd_trimmed = command.trim();
        if cmd_trimmed.is_empty() {
            return Err(BurlError::InvalidRequest(
                "container-exec command cannot be empty".to_string(),
            ));
        }

        let resolved_image = burl_core::resolve_container_exec_image(image_input)?;

        let policy = self.settings.policy_engine().await;
        let decision = policy.evaluate_command(cmd_trimmed);
        if decision.action == PolicyAction::Deny {
            let reason = if decision.reason.trim().is_empty() {
                "blocked by execution policy".to_string()
            } else {
                decision.reason.clone()
            };
            let _ = self
                .audit
                .record_command(NewCommandRun {
                    job_id,
                    job_title: job.title.clone(),
                    repo_path: job.repo_path.clone(),
                    agent: job.agent,
                    event_seq: None,
                    turn: None,
                    tool_call_id: None,
                    tool_name: "run_in_container".to_string(),
                    command: format!("[{resolved_image}] {cmd_trimmed}"),
                    working_dir: workdir.clone(),
                    started_at: Utc::now(),
                    finished_at: Some(Utc::now()),
                    duration_ms: Some(0),
                    exit_code: Some(126),
                    output_excerpt: Some(reason.clone()),
                    approval_outcome: ApprovalOutcome::PolicyDenied,
                    policy_action: Some(PolicyAction::Deny),
                    policy_rule: decision.rule_name,
                    actor_id: job.created_by,
                    actor_name: job.created_by_name.clone(),
                })
                .await;
            return Err(BurlError::Forbidden(format!(
                "container-exec command denied by policy: {reason}"
            )));
        }

        let workspace_path = match self.resolve_job_workspace_target(job_id).await {
            Ok(WorkspaceTarget::Local(p)) => p,
            _ => PathBuf::from("/workspace"),
        };

        let exec_id = Uuid::new_v4();
        let started_at = Utc::now();
        let cmd_preview: String = cmd_trimmed.chars().take(180).collect();
        let _ = self
            .emit_event(
                job_id,
                EventPayload::SystemNotice {
                    level: NoticeLevel::Info,
                    message: format!("[container-exec] Spawning {resolved_image}: {cmd_preview}"),
                },
            )
            .await;

        let spec = burl_core::ContainerExecSpec {
            job_id,
            exec_id,
            image: resolved_image.clone(),
            command: cmd_trimmed.to_string(),
            workdir: workdir.clone(),
            workspace_path,
            env,
            timeout_secs: timeout_secs.unwrap_or(600).clamp(10, 1800),
            cpu_limit,
            memory_limit,
        };

        let mut result = self.runner.run_ephemeral_container(spec).await?;
        result.output = self.redactor.redact_str(&result.output);
        let finished_at = Utc::now();

        let excerpt: String = result.output.chars().take(4000).collect();
        let _ = self
            .audit
            .record_command(NewCommandRun {
                job_id,
                job_title: job.title.clone(),
                repo_path: job.repo_path.clone(),
                agent: job.agent,
                event_seq: None,
                turn: None,
                tool_call_id: None,
                tool_name: "run_in_container".to_string(),
                command: format!("[{resolved_image}] {cmd_trimmed}"),
                working_dir: workdir,
                started_at,
                finished_at: Some(finished_at),
                duration_ms: Some(result.duration_ms as i64),
                exit_code: Some(result.exit_code),
                output_excerpt: (!excerpt.is_empty()).then_some(excerpt),
                approval_outcome: ApprovalOutcome::Auto,
                policy_action: Some(decision.action),
                policy_rule: decision.rule_name,
                actor_id: job.created_by,
                actor_name: job.created_by_name.clone(),
            })
            .await;

        let _ = self
            .emit_event(
                job_id,
                EventPayload::SystemNotice {
                    level: if result.exit_code == 0 {
                        NoticeLevel::Info
                    } else {
                        NoticeLevel::Warn
                    },
                    message: format!(
                        "[container-exec] {} finished (exit {}, {:.1}s)",
                        resolved_image,
                        result.exit_code,
                        result.duration_ms as f64 / 1000.0
                    ),
                },
            )
            .await;

        Ok(result)
    }

    pub fn allowed_repo_roots(&self) -> &[PathBuf] {
        &self.allowed_repo_roots
    }


    pub fn max_concurrent_jobs(&self) -> usize {
        self.scheduler.effective_global_max_concurrent()
    }

    pub fn max_concurrent_jobs_per_user(&self) -> Option<usize> {
        self.scheduler.effective_default_user_max_concurrent()
    }

    pub fn max_queued_jobs_per_user(&self) -> Option<usize> {
        self.scheduler.effective_default_user_max_queued()
    }

    pub fn fair_scheduling(&self) -> bool {
        self.scheduler.fair_scheduling()
    }

    pub fn apply_job_limits(&self, limits: JobQueueLimitsConfig) {
        self.scheduler.apply_limits(limits);
    }

    pub fn job_queue_status(&self, actor: Option<&ActorContext>) -> JobQueueStatus {
        let filter = actor.and_then(|a| {
            if a.role.can_manage_system() {
                None
            } else {
                Some(JobOwner::from_actor(a.user_id, &a.username, &a.display_name).key())
            }
        });
        self.scheduler.status_snapshot(filter.as_deref())
    }

    pub fn default_max_turns(&self) -> Option<u32> {
        self.default_max_turns
    }

    pub fn default_max_cost_usd(&self) -> Option<f64> {
        self.default_max_cost_usd
    }

    pub fn audit(&self) -> &Arc<AuditService> {
        &self.audit
    }

    pub fn max_job_age_secs(&self) -> Option<u64> {
        self.max_job_age.map(|d| d.as_secs())
    }

    pub fn max_audit_age_secs(&self) -> Option<u64> {
        self.max_audit_age.map(|d| d.as_secs())
    }

    pub fn max_jobs(&self) -> Option<usize> {
        self.max_jobs
    }

    pub fn k8s_pvc_mounted(&self) -> bool {
        self.k8s_pvc_mount_path.is_some()
    }

    fn verify_allowed_repo_path(&self, candidate: &Path) -> Result<()> {
        let canonical = std::fs::canonicalize(candidate).map_err(|_| {
            BurlError::InvalidRequest(format!(
                "repository path does not exist or is inaccessible: {}",
                candidate.display()
            ))
        })?;
        if self.layout.owner_of_path(&canonical) == ManagedPathOwner::System {
            return Err(BurlError::Forbidden(
                "cannot access Burl control-plane system directory as a repository".to_string(),
            ));
        }
        if self.allowed_repo_roots.is_empty() {
            return Ok(());
        }
        let repos_root = std::fs::canonicalize(&self.repos_dir)
            .unwrap_or_else(|_| self.repos_dir.clone());
        let projects_root = std::fs::canonicalize(&self.projects_dir)
            .unwrap_or_else(|_| self.projects_dir.clone());
        if canonical.starts_with(&repos_root)
            || canonical.starts_with(&projects_root)
            || self
                .allowed_repo_roots
                .iter()
                .any(|root| canonical.starts_with(root))
        {
            Ok(())
        } else {
            Err(BurlError::InvalidRequest(format!(
                "repository path '{}' is outside configured --allowed-repo-roots",
                candidate.display()
            )))
        }
    }

    /// Actor-aware repository/project path check enforcing per-user filesystem isolation:
    /// - Always blocks control-plane `system/` paths.
    /// - Blocks paths inside another user's `users/<other-uid>/` directory unless Admin/Operator.
    /// - Blocks paths belonging to another user's `Private` project (including legacy flat paths).
    /// - In multi-user mode with no explicit `--allowed-repo-roots`, restricts non-Admin/Operator
    ///   users to their own user tree, `shared/`, or the configured default repository path.
    pub async fn verify_allowed_repo_path_for_actor(
        &self,
        candidate: &Path,
        actor: &ActorContext,
    ) -> Result<()> {
        self.verify_allowed_repo_path(candidate)?;
        let canonical = std::fs::canonicalize(candidate).map_err(|_| {
            BurlError::InvalidRequest(format!(
                "repository path does not exist or is inaccessible: {}",
                candidate.display()
            ))
        })?;

        match self.layout.owner_of_path(&canonical) {
            ManagedPathOwner::System => {
                return Err(BurlError::Forbidden(
                    "cannot access Burl control-plane system directory".to_string(),
                ));
            }
            ManagedPathOwner::User(owner_uid) => {
                if !actor.role.can_manage_system() && actor.user_id != Some(owner_uid) {
                    return Err(BurlError::Forbidden(
                        "you do not have permission to access another user's private directory"
                            .to_string(),
                    ));
                }
            }
            ManagedPathOwner::Shared => {}
            ManagedPathOwner::External => {
                if self.multi_user_mode
                    && self.allowed_repo_roots.is_empty()
                    && !actor.role.can_manage_system()
                {
                    let default_canon = std::fs::canonicalize(
                        self.effective_default_repo_path().await,
                    )
                    .unwrap_or_else(|_| self.default_repo_path.clone());
                    if !canonical.starts_with(&default_canon) {
                        return Err(BurlError::Forbidden(
                            "arbitrary host paths are blocked in multi-user mode; use a project, cloned repository, or configure --allowed-repo-roots"
                                .to_string(),
                        ));
                    }
                }
            }
        }

        // Defense-in-depth for legacy flat projects: never allow pointing at another user's Private project.
        if !actor.role.can_manage_system() {
            if let Ok(projects) = self.store.list_projects().await {
                for proj in projects {
                    if proj.visibility == JobVisibility::Private
                        && !actor.owns_job(proj.created_by)
                    {
                        if let Ok(proj_canon) = std::fs::canonicalize(&proj.workspace_path) {
                            if canonical.starts_with(&proj_canon) {
                                return Err(BurlError::Forbidden(
                                    "you do not have permission to access another user's private project directory"
                                        .to_string(),
                                ));
                            }
                        }
                    }
                }
            }
        }

        Ok(())
    }

    pub fn subscribe_dashboard(&self) -> broadcast::Receiver<DashboardEvent> {
        self.dashboard_tx.subscribe()
    }

    pub async fn subscribe_job(&self, job_id: Uuid) -> broadcast::Receiver<JobEvent> {
        {
            let map = self.job_channels.read().await;
            if let Some(tx) = map.get(&job_id) {
                return tx.subscribe();
            }
        }
        let mut map = self.job_channels.write().await;
        let tx = map
            .entry(job_id)
            .or_insert_with(|| broadcast::channel(JOB_CHANNEL_CAPACITY).0);
        tx.subscribe()
    }

    pub async fn emit_notice(&self, job_id: Uuid, level: NoticeLevel, message: String) {
        let _ = self
            .emit_event(job_id, EventPayload::SystemNotice { level, message })
            .await;
    }

    async fn current_status(&self, job_id: Uuid) -> Option<JobStatus> {
        self.store
            .get_job(job_id)
            .await
            .ok()
            .flatten()
            .map(|j| j.status)
    }

    async fn persist_and_broadcast(&self, job_id: Uuid, payload: EventPayload) -> Result<JobEvent> {
        let redacted = self.redactor.redact_payload(payload);
        let event = self.store.append_event(job_id, redacted).await?;
        {
            let map = self.job_channels.read().await;
            if let Some(tx) = map.get(&job_id) {
                let _ = tx.send(event.clone());
            }
        }
        Ok(event)
    }

    async fn emit_event(&self, job_id: Uuid, payload: EventPayload) -> Result<JobEvent> {
        let usage_update = match &payload {
            EventPayload::UsageUpdated {
                turn,
                input_tokens,
                output_tokens,
                estimated_cost_usd,
                ..
            } => Some((*turn, *input_tokens, *output_tokens, *estimated_cost_usd)),
            _ => None,
        };

        let event = self.persist_and_broadcast(job_id, payload).await?;

        if let Some((turns, input_tokens, output_tokens, cost)) = usage_update {
            if let Ok(updated) = self
                .store
                .update_job_telemetry(job_id, turns, input_tokens, output_tokens, cost)
                .await
            {
                let _ = self.dashboard_tx.send(DashboardEvent::JobUpdated {
                    job: updated.clone(),
                });

                if !self.is_cancelled(job_id).await {
                    let mut stop_reason: Option<String> = None;

                    // For non-native agents that emit UsageUpdated telemetry, enforce max_cost_usd
                    // and max_turns guardrails by stopping the process when a budget is reached.
                    // (Native agent enforces its own guardrails cleanly with checkpoint preservation.)
                    if updated.agent != AgentKind::Native {
                        let cost_exceeded = match (cost, updated.max_cost_usd) {
                            (Some(current_cost), Some(max_cost))
                                if max_cost > 0.0 && current_cost >= max_cost =>
                            {
                                Some(format!(
                                    "Cost budget reached (${current_cost:.4} >= ${max_cost:.4}) — stopping job"
                                ))
                            }
                            _ => None,
                        };

                        let turns_exceeded = updated.max_turns.and_then(|max_turns| {
                            (max_turns > 0 && turns >= max_turns).then(|| {
                                format!("Turn limit reached ({turns} >= {max_turns}) — stopping job")
                            })
                        });
                        stop_reason = cost_exceeded.or(turns_exceeded);
                    }

                    // Mid-run monthly spend cap enforcement across ALL agent runtimes
                    if stop_reason.is_none() && cost.is_some_and(|c| c > 0.0) {
                        if let Err(e) = self
                            .check_monthly_spend_for_owner(
                                updated.created_by,
                                updated.created_by_name.as_deref(),
                            )
                            .await
                        {
                            stop_reason = Some(format!("{e} — stopping job"));
                        }
                    }

                    if let Some(reason) = stop_reason {
                        self.cancelled_jobs.write().await.insert(job_id);
                        let _ = self
                            .persist_and_broadcast(
                                job_id,
                                EventPayload::SystemNotice {
                                    level: NoticeLevel::Warn,
                                    message: reason,
                                },
                            )
                            .await;
                        if let Some(ctrl) = self.active_controls.read().await.get(&job_id) {
                            ctrl.cancel.cancel();
                        }
                        let _ = self.runner.cancel(job_id).await;
                    }
                }
            }
        }

        Ok(event)
    }

    async fn transition_status(
        &self,
        job_id: Uuid,
        from: Option<JobStatus>,
        to: JobStatus,
        message: Option<String>,
        exit_code: Option<i32>,
        error_message: Option<&str>,
    ) -> Result<Job> {
        let now = Utc::now();
        let started_at = (to == JobStatus::Running).then_some(now);
        let finished_at = to.is_terminal().then_some(now);
        let redacted_error = error_message.map(|m| self.redactor.redact_str(m));

        let _ = self
            .emit_event(job_id, EventPayload::StatusChanged { from, to, message })
            .await;

        let updated = self
            .store
            .update_job_status(
                job_id,
                to,
                started_at,
                finished_at,
                exit_code,
                redacted_error.as_deref(),
            )
            .await?;

        let _ = self.dashboard_tx.send(DashboardEvent::JobUpdated {
            job: updated.clone(),
        });
        if to.is_terminal() {
            self.notifier.notify_terminal(&updated);
        }
        if to == JobStatus::Succeeded && updated.auto_spawn_jobs {
            if let Some(mgr) = self.self_weak.upgrade() {
                let finished_job = updated.clone();
                tokio::spawn(mgr.handle_auto_spawn_on_succeeded(finished_job));
            }
        }
        Ok(updated)
    }

    /// Resolves how to access a job's workspace for file browsing, editing, and git operations:
    /// - Local worktree mode: returns `WorkspaceTarget::Local(path)`.
    /// - K8s mode with mounted shared RWX PVC (`--k8s-pvc-mount-path`): returns `WorkspaceTarget::Local(<mount>/job-<short12>)` if present on disk.
    /// - K8s mode fallback: returns `WorkspaceTarget::RemoteExec(job_id)` via `pods/exec`.
    pub async fn resolve_job_workspace_target(&self, job_id: Uuid) -> Result<WorkspaceTarget> {
        let job = self
            .store
            .get_job(job_id)
            .await?
            .ok_or(BurlError::JobNotFound(job_id))?;

        if self.runner_name == "k8s-pod" {
            if let Some(pvc_mount) = &self.k8s_pvc_mount_path {
                let job_dir = pvc_mount.join(workspace_subpath_for_job(job_id));
                if job_dir.is_dir() {
                    return Ok(WorkspaceTarget::Local(job_dir));
                }
            }
            return Ok(WorkspaceTarget::RemoteExec(job_id));
        }

        if self.runner_name == "nodes" || job.assigned_node_id.is_some() {
            if let Some(ref fleet) = self.node_fleet {
                if fleet.is_job_node_connected(job_id).await {
                    return Ok(WorkspaceTarget::RemoteExec(job_id));
                }
                let mirror = fleet.node_workspace_mirror_dir(job_id);
                if mirror.is_dir() {
                    return Ok(WorkspaceTarget::Local(mirror));
                }
            }
            return Err(BurlError::InvalidState(format!(
                "remote compute node '{}' is offline and no synced workspace mirror is available",
                job.assigned_node_name
                    .as_deref()
                    .unwrap_or("unknown")
            )));
        }

        let has_provisioned_ws = job
            .workspace_path
            .as_deref()
            .is_some_and(|p| !p.trim().is_empty());

        let path = job
            .workspace_path
            .as_deref()
            .filter(|p| !p.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(&job.repo_path));

        if !has_provisioned_ws {
            self.verify_allowed_repo_path(&path)?;
        }

        if !path.exists() {
            return Err(BurlError::InvalidState(format!(
                "workspace path does not exist: {}",
                path.display()
            )));
        }

        Ok(WorkspaceTarget::Local(path))
    }

    pub async fn resolve_job_workspace(&self, job_id: Uuid) -> Result<PathBuf> {
        match self.resolve_job_workspace_target(job_id).await? {
            WorkspaceTarget::Local(p) => Ok(p),
            WorkspaceTarget::RemoteExec(_) => Err(BurlError::InvalidRequest(
                "host workspace and PTY access is disabled when running in k8s-pod mode"
                    .to_string(),
            )),
        }
    }

    /// Computes the live monthly USD spend utilization for the global instance and the actor.
    pub async fn get_monthly_spend_status(
        &self,
        actor: &ActorContext,
    ) -> Result<MonthlySpendStatus> {
        let now = Utc::now();
        let limits = self.settings.get_spend_limits().await?;
        let month_start = utc_month_start(now);
        let (global_spent, user_spent) = self
            .store
            .monthly_spend_totals(month_start, actor.user_id)
            .await?;
        Ok(MonthlySpendStatus::compute(
            now,
            global_spent,
            user_spent,
            &limits,
            actor.user_id,
            Some(actor.username.as_str()),
        ))
    }

    async fn check_monthly_spend_for_owner(
        &self,
        user_id: Option<Uuid>,
        username_or_display: Option<&str>,
    ) -> Result<()> {
        let limits = self.settings.get_spend_limits().await?;
        let global_lim = limits.effective_global_limit();
        let user_lim = limits.effective_user_limit(user_id, username_or_display);
        if global_lim.is_none() && user_lim.is_none() {
            return Ok(());
        }

        let now = Utc::now();
        let month_start = utc_month_start(now);
        let (global_spent, user_spent) = self
            .store
            .monthly_spend_totals(month_start, user_id)
            .await?;

        if let Some(lim) = global_lim {
            if global_spent >= lim {
                return Err(BurlError::Forbidden(format!(
                    "monthly global USD spend limit reached (${global_spent:.2} / ${lim:.2}); ask an admin to raise the cap in Analytics"
                )));
            }
        }
        if let Some(lim) = user_lim {
            if user_spent >= lim {
                let label = username_or_display.unwrap_or("user");
                return Err(BurlError::Forbidden(format!(
                    "monthly user USD spend limit reached (${user_spent:.2} / ${lim:.2}) for {label}; ask an admin to raise your cap in Analytics"
                )));
            }
        }
        Ok(())
    }

    async fn allow_repo_local_for_user(&self, user_id: Option<Uuid>) -> bool {
        let Some(uid) = user_id else {
            return false;
        };
        self.store
            .get_user(uid)
            .await
            .ok()
            .flatten()
            .is_some_and(|u| !u.disabled && u.role.can_manage_system())
    }

    async fn evict_finished_job_memory(&self, job_id: Uuid) {
        self.active_controls.write().await.remove(&job_id);
        self.pending_approvals
            .write()
            .await
            .retain(|(jid, _), _| *jid != job_id);
        self.worker_sessions.write().await.remove(&job_id);
        self.cancelled_jobs.write().await.remove(&job_id);
        self.workspaces.write().await.remove(&job_id);
        if let Some(ref fleet) = self.node_fleet {
            fleet.clear_job_owner_username(job_id).await;
        }
        let mut ch = self.job_channels.write().await;
        if let Some(tx) = ch.get(&job_id) {
            if tx.receiver_count() == 0 {
                ch.remove(&job_id);
            }
        }
    }

    /// Enforces configured monthly global and per-user USD spend caps prior to launching a job.
    pub async fn enforce_monthly_spend_limits(&self, actor: &ActorContext) -> Result<()> {
        self.check_monthly_spend_for_owner(actor.user_id, Some(actor.username.as_str()))
            .await
    }

    async fn resolve_job_owner(&self, job: &Job, fallback_actor: Option<&ActorContext>) -> JobOwner {
        if let Some(uid) = job.created_by {
            if let Ok(Some(user)) = self.store.get_user(uid).await {
                return JobOwner::from_actor(Some(uid), &user.username, &user.display_name);
            }
            return JobOwner::from_actor(
                Some(uid),
                "",
                job.created_by_name.as_deref().unwrap_or(""),
            );
        }
        if let Some(actor) = fallback_actor {
            return JobOwner::from_actor(actor.user_id, &actor.username, &actor.display_name);
        }
        let name = job.created_by_name.as_deref().unwrap_or("");
        JobOwner::from_actor(None, name, name)
    }

    /// Fails fast when a job targets an unsupported/unknown named queue or explicitly targets a
    /// node (`node:<name>`) or dedicated queue whose enrolled compute nodes are exclusively
    /// assigned to other users.
    async fn validate_node_assignment_access(
        &self,
        required_tags: &[String],
        job_queue: Option<&str>,
        actor: &ActorContext,
    ) -> Result<()> {
        let dedicated_queue = job_queue
            .and_then(burl_core::normalize_queue_name)
            .filter(|q| q != burl_core::DEFAULT_QUEUE_NAME);
        if let Some(ref q) = dedicated_queue {
            if self.runner_name == "k8s" {
                return Err(BurlError::InvalidRequest(format!(
                    "Queue '{q}' cannot be used with the Kubernetes runner; omit --queue or use 'default'."
                )));
            }
        }
        if required_tags.is_empty() && dedicated_queue.is_none() {
            return Ok(());
        }
        let nodes = self.store.list_runner_nodes().await?;
        let matching_by_capability: Vec<&burl_core::RunnerNode> = nodes
            .iter()
            .filter(|n| {
                burl_core::node_matches_required_tags(&n.name, &n.tags, required_tags)
                    && burl_core::node_matches_queue(&n.assigned_queues, job_queue)
            })
            .collect();
        if matching_by_capability.is_empty() {
            // Reject unknown named queues so users cannot invent arbitrary queue names to
            // bypass per-user caps or tie up global slots waiting on non-existent nodes.
            if let Some(ref q) = dedicated_queue {
                let known_queue = nodes
                    .iter()
                    .any(|n| burl_core::node_matches_queue(&n.assigned_queues, Some(q)))
                    || self.scheduler.has_configured_queue(q);
                if !known_queue {
                    if actor.role.can_manage_system() {
                        return Err(BurlError::InvalidRequest(format!(
                            "Unknown queue '{q}': no compute nodes or queue limits are configured for this queue."
                        )));
                    }
                    return Err(BurlError::Forbidden(
                        "No authorized compute nodes are available for the requested queue/tags."
                            .to_string(),
                    ));
                }
            }
            // For non-admins pinning a specific node (`node:<name>`), avoid leaking whether a
            // node name exists vs. is assigned to someone else.
            if !actor.role.can_manage_system()
                && required_tags.iter().any(|t| t.starts_with("node:"))
            {
                return Err(BurlError::Forbidden(
                    "No authorized compute nodes are available for the requested queue/tags."
                        .to_string(),
                ));
            }
            return Ok(());
        }
        let any_authorized = matching_by_capability.iter().any(|n| {
            burl_core::node_allows_user(&n.assigned_users, actor.user_id, Some(&actor.username))
        });
        if !any_authorized {
            return Err(BurlError::Forbidden(
                "No authorized compute nodes are available for the requested queue/tags."
                    .to_string(),
            ));
        }
        Ok(())
    }

    pub async fn create_and_start_job(
        self: &Arc<Self>,
        req: CreateJobRequest,
        actor: &ActorContext,
    ) -> Result<Job> {
        self.create_and_start_job_with_env(req, actor, HashMap::new()).await
    }

    pub async fn create_and_start_job_with_env(
        self: &Arc<Self>,
        req: CreateJobRequest,
        actor: &ActorContext,
        extra_env: HashMap<String, String>,
    ) -> Result<Job> {
        self.create_and_start_job_internal(req, actor, extra_env, None, None)
            .await
    }

    async fn create_and_start_job_internal(
        self: &Arc<Self>,
        req: CreateJobRequest,
        actor: &ActorContext,
        extra_env: HashMap<String, String>,
        comparison_id: Option<Uuid>,
        parent_lineage: Option<(Uuid, u32)>,
    ) -> Result<Job> {
        let _spend_guard = self.spend_limit_lock.lock().await;
        self.enforce_monthly_spend_limits(actor).await?;
        let job_queue = match req.queue.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            None => None,
            Some(raw) => match burl_core::normalize_queue_name(raw) {
                Some(norm) => Some(norm),
                None => {
                    return Err(BurlError::InvalidRequest(format!(
                        "Invalid queue name '{raw}': use 1-64 ASCII letters, digits, '-', '_', or '.'"
                    )));
                }
            },
        };
        let normalized_tags = burl_core::normalize_runner_tags(&req.runner_tags);
        self.validate_node_assignment_access(&normalized_tags, job_queue.as_deref(), actor)
            .await?;
        let job_owner = JobOwner::from_actor(actor.user_id, &actor.username, &actor.display_name);
        self.scheduler
            .check_queue_capacity(job_queue.as_deref(), &job_owner)?;

        let has_cmd_override = req
            .command_override
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty());

        if req.prompt.trim().is_empty() && !has_cmd_override {
            return Err(BurlError::InvalidRequest(
                "prompt (or command_override) cannot be empty".to_string(),
            ));
        }

        let runtime_plugin_id = req
            .runtime_plugin_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase());
        let effective_agent = if runtime_plugin_id.is_some() {
            AgentKind::Plugin
        } else {
            req.agent
        };

        let allow_privileged_exec = actor.role.can_manage_system();
        if !allow_privileged_exec {
            if effective_agent == AgentKind::CustomShell {
                return Err(BurlError::Forbidden(
                    "custom-shell agent requires Admin or Operator role".to_string(),
                ));
            }
            if has_cmd_override {
                return Err(BurlError::Forbidden(
                    "command_override requires Admin or Operator role".to_string(),
                ));
            }
        }

        if self.is_containerized_runner() && effective_agent == AgentKind::Acp {
            return Err(BurlError::InvalidRequest(format!(
                "agent '{}' executes on the control-plane host and is disabled in {} mode; select Native Rust Agent or a containerized CLI agent",
                effective_agent, self.runner_name
            )));
        }

        // Resolve optional Project & Task linkage before repository resolution
        let mut resolved_project_id = req.project_id;
        let resolved_task_id = req.task_id;
        let mut linked_task = None;
        if let Some(tid) = resolved_task_id {
            let task = self
                .store
                .get_project_task(tid)
                .await?
                .ok_or_else(|| BurlError::NotFound(format!("project task '{tid}' not found")))?;
            if let Some(pid) = resolved_project_id {
                if task.project_id != pid {
                    return Err(BurlError::InvalidRequest(
                        "task does not belong to the specified project".to_string(),
                    ));
                }
            } else {
                resolved_project_id = Some(task.project_id);
            }
            linked_task = Some(task);
        }

        let linked_project = if let Some(pid) = resolved_project_id {
            let proj = self
                .store
                .get_project(pid)
                .await?
                .ok_or_else(|| BurlError::NotFound(format!("project '{pid}' not found")))?;
            if !actor
                .role
                .can_view_job(proj.visibility, actor.owns_job(proj.created_by))
            {
                return Err(BurlError::Forbidden(
                    "you do not have permission to run jobs in this private project".to_string(),
                ));
            }
            Some(proj)
        } else {
            None
        };

        let base_branch = match req
            .base_branch
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                linked_task
                    .as_ref()
                    .and_then(|t| t.base_branch.clone())
                    .filter(|s| !s.trim().is_empty())
            })
            .or_else(|| {
                linked_project
                    .as_ref()
                    .and_then(|p| p.default_branch.clone())
                    .filter(|s| !s.trim().is_empty())
            }) {
            Some(b) => {
                validate_git_ref_name(&b)?;
                Some(b)
            }
            None => None,
        };

        let model = match req
            .model
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        {
            Some(m) => {
                validate_model_name(&m)?;
                Some(m)
            }
            None => None,
        };
        let orchestrator_model = match req
            .orchestrator_model
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        {
            Some(m) => {
                validate_model_name(&m)?;
                Some(m)
            }
            None => None,
        };

        let effective_default = self.effective_default_repo_path().await;
        let mut repo_path = req
            .repo_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| linked_project.as_ref().map(|p| p.workspace_path.clone()))
            .unwrap_or_else(|| effective_default.display().to_string());

        if let Some(ref proj) = linked_project {
            if self.runner_name == "k8s-pod"
                && self.k8s_pvc_mount_path.is_none()
                && !crate::repos::is_remote_git_url(&repo_path)
            {
                if let Some(ref remote_url) = proj.repo_url {
                    repo_path = remote_url.clone();
                } else {
                    return Err(BurlError::InvalidState(
                        "running jobs against uploaded projects in Kubernetes mode requires a shared RWX PVC (configure BURL_K8S_PVC_NAME and BURL_K8S_PVC_MOUNT_PATH)"
                            .to_string(),
                    ));
                }
            }
        }

        if repo_path.starts_with('-') {
            return Err(BurlError::InvalidRequest(
                "repo_path cannot start with '-'".to_string(),
            ));
        }

        if crate::repos::is_remote_git_url(&repo_path) {
            if self.runner_name != "k8s-pod" {
                let auth = self
                    .settings
                    .resolve_git_auth_for_user(Some(&repo_path), None, actor.user_id)
                    .await?;
                let target_repos_dir = match actor.user_id {
                    Some(uid) if self.multi_user_mode => {
                        let d = self.layout.user_repos_dir(uid);
                        let _ = burl_core::ensure_private_dir(&d);
                        d
                    }
                    _ => self.layout.shared_repos_dir(),
                };
                let cloned = repos::clone_or_fetch_repo(
                    &target_repos_dir,
                    &repo_path,
                    None,
                    auth.as_ref(),
                )
                .await?;
                repo_path = cloned.path;
            }
        } else {
            self.verify_allowed_repo_path_for_actor(Path::new(&repo_path), actor)
                .await?;
        }

        if effective_agent == AgentKind::Plugin {
            let pid = runtime_plugin_id.as_deref().ok_or_else(|| {
                BurlError::InvalidRequest(
                    "agent 'plugin' requires a non-empty 'runtime_plugin_id'".to_string(),
                )
            })?;
            let plugin = self
                .settings
                .resolve_runtime_plugin(pid, Some(Path::new(&repo_path)), allow_privileged_exec)
                .await
                .ok_or_else(|| {
                    BurlError::InvalidRequest(format!("runtime plugin '{pid}' is not registered"))
                })?;
            if !plugin.def.enabled {
                return Err(BurlError::InvalidRequest(format!(
                    "runtime plugin '{pid}' is disabled"
                )));
            }
            if self.is_containerized_runner() && plugin.def.protocol == RuntimePluginProtocol::Acp {
                return Err(BurlError::InvalidRequest(format!(
                    "ACP runtime plugin '{pid}' executes on the control-plane host and is disabled in {} mode",
                    self.runner_name
                )));
            }
        }

        let title = req
            .title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| derive_title(&req.prompt));

        let max_turns = req.max_turns.filter(|&t| t > 0).or(self.default_max_turns);
        let max_cost_usd = req
            .max_cost_usd
            .filter(|&c| c > 0.0)
            .or(self.default_max_cost_usd);
        let thinking_token_budget = req.thinking_token_budget.filter(|&b| b > 0);
        let orchestrator_thinking_token_budget =
            req.orchestrator_thinking_token_budget.filter(|&b| b > 0);
        let system_prompt = req
            .system_prompt
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let system_prompt_replace = req.system_prompt_replace && system_prompt.is_some();

        let auto_spawn_cfg = self
            .settings
            .get_auto_spawn_config()
            .await
            .unwrap_or_default();
        let auto_spawn_jobs = req
            .auto_spawn_jobs
            .unwrap_or(auto_spawn_cfg.default_enabled);
        let auto_spawn_max_depth = if auto_spawn_jobs {
            Some(auto_spawn_cfg.effective_max_depth(req.auto_spawn_max_depth))
        } else {
            req.auto_spawn_max_depth
                .map(|d| d.min(auto_spawn_cfg.hard_max_depth))
        };
        let auto_spawn_max_children = if auto_spawn_jobs {
            Some(auto_spawn_cfg.effective_max_children(req.auto_spawn_max_children))
        } else {
            req.auto_spawn_max_children
                .map(|c| c.clamp(1, auto_spawn_cfg.hard_max_children))
        };
        let (parent_job_id, spawn_depth) = match parent_lineage {
            Some((pid, depth)) => (Some(pid), depth),
            None => (None, 0),
        };

        let job = Job {
            id: Uuid::new_v4(),
            title,
            prompt: req.prompt,
            agent: effective_agent,
            runtime_plugin_id,
            repo_path,
            base_branch,
            worktree_branch: None,
            workspace_path: None,
            command_override: req.command_override.filter(|s| !s.trim().is_empty()),
            model,
            status: JobStatus::Queued,
            exit_code: None,
            error_message: None,
            created_at: Utc::now(),
            started_at: None,
            finished_at: None,
            last_seq: 0,
            turns: 0,
            input_tokens: 0,
            output_tokens: 0,
            estimated_cost_usd: None,
            has_checkpoint: false,
            require_approval: req.require_approval,
            max_turns,
            max_cost_usd,
            thinking_token_budget,
            orchestrator_model,
            orchestrator_thinking_token_budget,
            system_prompt,
            system_prompt_replace,
            created_by: actor.user_id,
            created_by_name: Some(actor.display_name.clone()),
            visibility: req.visibility.unwrap_or_else(|| {
                linked_project
                    .as_ref()
                    .map(|p| p.visibility)
                    .unwrap_or(self.default_visibility)
            }),
            comparison_id,
            project_id: resolved_project_id,
            task_id: resolved_task_id,
            runner_tags: normalized_tags,
            queue: job_queue,
            assigned_node_id: None,
            assigned_node_name: None,
            auto_spawn_jobs,
            auto_spawn_max_depth,
            auto_spawn_max_children,
            parent_job_id,
            spawn_depth,
            applied_to_project_at: None,
            applied_commit_sha: None,
        };

        // Atomically reserve/enqueue in the scheduler while still holding `_spend_guard` so
        // concurrent POST bursts cannot race past `max_queued_jobs_per_user`.
        let acquire_outcome = self.scheduler.enqueue_checked(
            job.id,
            job.queue.as_deref(),
            job_owner.clone(),
        )?;

        if let Err(e) = self.store.create_job(&job).await {
            self.scheduler.cancel_queued(job.id);
            drop(acquire_outcome);
            return Err(e);
        }
        if let Some(ref fleet) = self.node_fleet {
            fleet
                .register_job_owner_username(job.id, actor.username.clone())
                .await;
        }
        if let Some(pid) = resolved_project_id {
            let _ = self.store.touch_project(pid).await;
        }
        if let Some(mut task) = linked_task {
            task.latest_job_id = Some(job.id);
            if task.status == burl_core::ProjectTaskStatus::Todo {
                task.status = burl_core::ProjectTaskStatus::InProgress;
            }
            task.updated_at = Utc::now();
            let _ = self.store.update_project_task(&task).await;
        }
        {
            let mut map = self.job_channels.write().await;
            map.entry(job.id)
                .or_insert_with(|| broadcast::channel(JOB_CHANNEL_CAPACITY).0);
        }
        self.queued_cancels
            .write()
            .await
            .insert(job.id, CancellationToken::new());

        let _ = self
            .emit_event(
                job.id,
                EventPayload::StatusChanged {
                    from: None,
                    to: JobStatus::Queued,
                    message: Some(match job.runtime_plugin_id.as_deref() {
                        Some(pid) => format!("Job queued with runtime plugin '{pid}'"),
                        None => format!("Job queued with agent '{}'", job.agent),
                    }),
                },
            )
            .await;

        let created = self.store.get_job(job.id).await?.unwrap_or(job);
        let _ = self.dashboard_tx.send(DashboardEvent::JobCreated {
            job: created.clone(),
        });

        drop(_spend_guard);
        let mgr = Arc::clone(self);
        let job_clone = created.clone();
        tokio::spawn(async move {
            mgr.execute_job(
                job_clone,
                acquire_outcome,
                None,
                None,
                extra_env,
                allow_privileged_exec,
            )
            .await;
        });

        Ok(created)
    }

    // --- Phase 18: Parallel "Best-of-N" / Model Arena Comparisons ---

    pub async fn create_comparison(
        self: &Arc<Self>,
        req: CreateComparisonRequest,
        actor: &ActorContext,
    ) -> Result<ComparisonDetail> {
        self.enforce_monthly_spend_limits(actor).await?;

        if req.variants.len() < 2 || req.variants.len() > 4 {
            return Err(BurlError::InvalidRequest(
                "comparison requires between 2 and 4 variants".to_string(),
            ));
        }

        let prompt_empty = req.prompt.trim().is_empty();
        if prompt_empty
            && req.variants.iter().any(|v| {
                v.command_override
                    .as_deref()
                    .map(str::trim)
                    .unwrap_or("")
                    .is_empty()
            })
        {
            return Err(BurlError::InvalidRequest(
                "prompt cannot be empty unless every variant specifies command_override".to_string(),
            ));
        }

        let cmp_project = if let Some(pid) = req.project_id {
            let proj = self
                .store
                .get_project(pid)
                .await?
                .ok_or_else(|| BurlError::NotFound(format!("project '{pid}' not found")))?;
            if !actor
                .role
                .can_view_job(proj.visibility, actor.owns_job(proj.created_by))
            {
                return Err(BurlError::Forbidden(
                    "you do not have permission to run comparisons in this private project"
                        .to_string(),
                ));
            }
            Some(proj)
        } else {
            None
        };

        let base_branch = match req
            .base_branch
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                cmp_project
                    .as_ref()
                    .and_then(|p| p.default_branch.as_deref())
                    .filter(|s| !s.trim().is_empty())
            }) {
            Some(b) => {
                validate_git_ref_name(b)?;
                Some(b.to_string())
            }
            None => None,
        };

        let effective_default = self.effective_default_repo_path().await;
        let mut repo_path = req
            .repo_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| cmp_project.as_ref().map(|p| p.workspace_path.clone()))
            .unwrap_or_else(|| effective_default.display().to_string());

        if repo_path.starts_with('-') {
            return Err(BurlError::InvalidRequest(
                "repo_path cannot start with '-'".to_string(),
            ));
        }

        if crate::repos::is_remote_git_url(&repo_path) {
            if self.runner_name != "k8s-pod" {
                let auth = self
                    .settings
                    .resolve_git_auth_for_user(Some(&repo_path), None, actor.user_id)
                    .await?;
                let target_repos_dir = match actor.user_id {
                    Some(uid) if self.multi_user_mode => {
                        let d = self.layout.user_repos_dir(uid);
                        let _ = burl_core::ensure_private_dir(&d);
                        d
                    }
                    _ => self.layout.shared_repos_dir(),
                };
                let cloned = repos::clone_or_fetch_repo(
                    &target_repos_dir,
                    &repo_path,
                    None,
                    auth.as_ref(),
                )
                .await?;
                repo_path = cloned.path;
            }
        } else {
            self.verify_allowed_repo_path_for_actor(Path::new(&repo_path), actor)
                .await?;
        }

        // Pre-validate every variant before persisting comparison or spawning any jobs
        let allow_privileged_exec = actor.role.can_manage_system();
        let mut normalized_variants = Vec::with_capacity(req.variants.len());
        for (idx, variant) in req.variants.iter().enumerate() {
            let runtime_plugin_id = variant
                .runtime_plugin_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.to_ascii_lowercase());
            let effective_agent = if runtime_plugin_id.is_some() {
                AgentKind::Plugin
            } else {
                variant.agent
            };

            if !allow_privileged_exec {
                if effective_agent == AgentKind::CustomShell {
                    return Err(BurlError::Forbidden(format!(
                        "variant {}: custom-shell agent requires Admin or Operator role",
                        idx + 1
                    )));
                }
                if variant
                    .command_override
                    .as_deref()
                    .map(str::trim)
                    .is_some_and(|s| !s.is_empty())
                {
                    return Err(BurlError::Forbidden(format!(
                        "variant {}: command_override requires Admin or Operator role",
                        idx + 1
                    )));
                }
            }

            if self.is_containerized_runner() && effective_agent == AgentKind::Acp {
                return Err(BurlError::InvalidRequest(format!(
                    "variant {}: agent '{}' executes on the control-plane host and is disabled in {} mode",
                    idx + 1,
                    effective_agent,
                    self.runner_name
                )));
            }

            let model = match variant
                .model
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(m) => {
                    validate_model_name(m)?;
                    Some(m.to_string())
                }
                None => None,
            };

            if effective_agent == AgentKind::Plugin {
                let pid = runtime_plugin_id.as_deref().ok_or_else(|| {
                    BurlError::InvalidRequest(format!(
                        "variant {}: agent 'plugin' requires a non-empty 'runtime_plugin_id'",
                        idx + 1
                    ))
                })?;
                let plugin = self
                    .settings
                    .resolve_runtime_plugin(pid, Some(Path::new(&repo_path)), allow_privileged_exec)
                    .await
                    .ok_or_else(|| {
                        BurlError::InvalidRequest(format!(
                            "variant {}: runtime plugin '{pid}' is not registered",
                            idx + 1
                        ))
                    })?;
                if !plugin.def.enabled {
                    return Err(BurlError::InvalidRequest(format!(
                        "variant {}: runtime plugin '{pid}' is disabled",
                        idx + 1
                    )));
                }
                if self.is_containerized_runner()
                    && plugin.def.protocol == RuntimePluginProtocol::Acp
                {
                    return Err(BurlError::InvalidRequest(format!(
                        "variant {}: ACP runtime plugin '{pid}' is disabled in {} mode",
                        idx + 1,
                        self.runner_name
                    )));
                }
            }

            let label = derive_variant_label(variant, idx);
            normalized_variants.push((
                label,
                effective_agent,
                runtime_plugin_id,
                model,
                variant
                    .command_override
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string),
            ));
        }

        let title = req
            .title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| derive_title(&req.prompt));

        let resolved_cmp_visibility = req.visibility.unwrap_or_else(|| {
            cmp_project
                .as_ref()
                .map(|p| p.visibility)
                .unwrap_or(self.default_visibility)
        });
        let comparison = JobComparison {
            id: Uuid::new_v4(),
            title: title.clone(),
            prompt: req.prompt.clone(),
            repo_path: repo_path.clone(),
            base_branch: base_branch.clone(),
            winner_job_id: None,
            created_by: actor.user_id,
            created_by_name: Some(actor.display_name.clone()),
            visibility: resolved_cmp_visibility,
            created_at: Utc::now(),
            resolved_at: None,
            project_id: req.project_id,
        };

        let comparison_owner =
            JobOwner::from_actor(actor.user_id, &actor.username, &actor.display_name);
        self.scheduler
            .check_queue_capacity_n(None, &comparison_owner, normalized_variants.len())?;

        self.store.create_comparison(&comparison).await?;

        for (label, agent, runtime_plugin_id, model, command_override) in normalized_variants {
            let job_req = CreateJobRequest {
                title: Some(format!("[Arena · {label}] {title}")),
                prompt: req.prompt.clone(),
                agent,
                runtime_plugin_id,
                repo_path: Some(repo_path.clone()),
                base_branch: base_branch.clone(),
                command_override,
                model,
                require_approval: req.require_approval,
                max_turns: req.max_turns,
                max_cost_usd: req.max_cost_usd,
                thinking_token_budget: req.thinking_token_budget,
                orchestrator_model: req.orchestrator_model.clone(),
                orchestrator_thinking_token_budget: req.orchestrator_thinking_token_budget,
                system_prompt: None,
                system_prompt_replace: false,
                visibility: Some(resolved_cmp_visibility),
                project_id: req.project_id,
                task_id: None,
                runner_tags: Vec::new(),
                queue: None,
                auto_spawn_jobs: Some(false),
                auto_spawn_max_depth: None,
                auto_spawn_max_children: None,
            };
            self.create_and_start_job_internal(
                job_req,
                actor,
                HashMap::new(),
                Some(comparison.id),
                None,
            )
            .await?;
        }

        self.build_comparison_detail(comparison, true).await
    }

    pub async fn list_comparisons(&self, actor: &ActorContext) -> Result<Vec<ComparisonDetail>> {
        let all = self.store.list_comparisons().await?;
        let mut out = Vec::new();
        for cmp in all {
            if !actor
                .role
                .can_view_job(cmp.visibility, actor.owns_job(cmp.created_by))
            {
                continue;
            }
            // Avoid N+1 `git diff` subprocesses when listing comparisons; use persisted audit metrics.
            out.push(self.build_comparison_detail(cmp, false).await?);
        }
        Ok(out)
    }

    pub async fn get_comparison(
        &self,
        id: Uuid,
        actor: &ActorContext,
    ) -> Result<ComparisonDetail> {
        let cmp = self
            .store
            .get_comparison(id)
            .await?
            .ok_or_else(|| BurlError::NotFound(format!("comparison '{id}' not found")))?;
        if !actor
            .role
            .can_view_job(cmp.visibility, actor.owns_job(cmp.created_by))
        {
            return Err(BurlError::Forbidden(
                "you do not have permission to view this private comparison".to_string(),
            ));
        }
        self.build_comparison_detail(cmp, true).await
    }

    pub async fn promote_comparison_winner(
        &self,
        id: Uuid,
        req: PromoteWinnerRequest,
        actor: &ActorContext,
    ) -> Result<ComparisonDetail> {
        let cmp = self
            .store
            .get_comparison(id)
            .await?
            .ok_or_else(|| BurlError::InvalidRequest(format!("comparison '{id}' not found")))?;
        let is_owner = actor.owns_job(cmp.created_by);
        if !actor.role.can_view_job(cmp.visibility, is_owner) {
            return Err(BurlError::Forbidden(
                "you do not have permission to view this private comparison".to_string(),
            ));
        }
        if !actor.role.can_write_job(is_owner) {
            return Err(BurlError::Forbidden(format!(
                "role '{}' cannot promote a winner for this comparison",
                actor.role
            )));
        }

        if let Some(existing_winner) = cmp.winner_job_id {
            if existing_winner != req.winner_job_id {
                return Err(BurlError::InvalidState(format!(
                    "comparison '{id}' already has a promoted winner ('{existing_winner}')"
                )));
            }
        }

        let jobs = self.store.list_jobs_for_comparison(id).await?;
        let winner = jobs.iter().find(|j| j.id == req.winner_job_id).ok_or_else(|| {
            BurlError::InvalidRequest(format!(
                "job '{}' does not belong to comparison '{id}'",
                req.winner_job_id
            ))
        })?;
        if winner.status != JobStatus::Succeeded {
            return Err(BurlError::InvalidState(format!(
                "cannot promote job '{}' with status '{}' as winner (must be succeeded)",
                winner.id, winner.status
            )));
        }

        let updated = self
            .store
            .set_comparison_winner(id, req.winner_job_id)
            .await?
            .ok_or_else(|| BurlError::NotFound(format!("comparison '{id}' not found")))?;

        let _ = self
            .emit_event(
                req.winner_job_id,
                EventPayload::SystemNotice {
                    level: NoticeLevel::Info,
                    message: format!(
                        "{} promoted this variant as the Arena winner for '{}'",
                        actor.display_name, updated.title
                    ),
                },
            )
            .await;

        for loser in jobs.into_iter().filter(|j| j.id != req.winner_job_id) {
            if loser.status.is_active() {
                let _ = self.cancel_job(loser.id).await;
            }
            if req.cleanup_losers {
                // Give a freshly cancelled loser a brief window to settle before removing its worktree.
                let mut can_delete = loser.status.is_terminal();
                if !can_delete {
                    for _ in 0..10 {
                        tokio::time::sleep(Duration::from_millis(150)).await;
                        if let Ok(Some(fresh)) = self.store.get_job(loser.id).await {
                            if fresh.status.is_terminal() {
                                can_delete = true;
                                break;
                            }
                        }
                    }
                }
                if can_delete {
                    if let Err(e) = self.delete_job(loser.id).await {
                        warn!(job_id = %loser.id, error = %e, "failed to clean up losing arena variant");
                    }
                }
            }
        }

        self.build_comparison_detail(updated, true).await
    }

    pub async fn delete_comparison(
        &self,
        id: Uuid,
        delete_jobs: bool,
        actor: &ActorContext,
    ) -> Result<bool> {
        let Some(cmp) = self.store.get_comparison(id).await? else {
            return Ok(false);
        };
        let is_owner = actor.owns_job(cmp.created_by);
        if !actor.role.can_view_job(cmp.visibility, is_owner) {
            return Err(BurlError::Forbidden(
                "you do not have permission to view this private comparison".to_string(),
            ));
        }
        if !actor.role.can_write_job(is_owner) {
            return Err(BurlError::Forbidden(format!(
                "role '{}' cannot delete this comparison",
                actor.role
            )));
        }

        if delete_jobs {
            let jobs = self.store.list_jobs_for_comparison(id).await?;
            for job in jobs {
                if job.status.is_active() {
                    let _ = self.cancel_job(job.id).await;
                    for _ in 0..8 {
                        tokio::time::sleep(Duration::from_millis(120)).await;
                        if let Ok(Some(fresh)) = self.store.get_job(job.id).await {
                            if fresh.status.is_terminal() {
                                break;
                            }
                        }
                    }
                }
                let _ = self.delete_job(job.id).await;
            }
        }

        self.store.delete_comparison(id).await
    }

    async fn build_comparison_detail(
        &self,
        comparison: JobComparison,
        include_live_git: bool,
    ) -> Result<ComparisonDetail> {
        let jobs = self.store.list_jobs_for_comparison(comparison.id).await?;
        let mut variants = Vec::with_capacity(jobs.len());

        for job in jobs {
            let variant_label = extract_variant_label(&job);
            let duration_secs = job.started_at.map(|started| {
                let end = job.finished_at.unwrap_or_else(Utc::now);
                (end - started).num_seconds().max(0)
            });

            let (
                commands_total,
                commands_failed,
                last_command_exit_code,
                audit_files,
                audit_added,
                audit_removed,
            ) = match self.store.get_job_audit(job.id).await {
                Ok(audit) => {
                    let total = audit.commands.len();
                    let failed = audit
                        .commands
                        .iter()
                        .filter(|c| c.exit_code.map(|ec| ec != 0).unwrap_or(false))
                        .count();
                    let last_exit = audit.commands.last().and_then(|c| c.exit_code);
                    let mut paths = Vec::new();
                    let mut seen = HashSet::new();
                    let mut added: usize = 0;
                    let mut removed: usize = 0;
                    for fc in &audit.file_changes {
                        if seen.insert(fc.path.clone()) {
                            paths.push(fc.path.clone());
                        }
                        added += usize::try_from(fc.added_lines.max(0)).unwrap_or(0);
                        removed += usize::try_from(fc.removed_lines.max(0)).unwrap_or(0);
                    }
                    (total, failed, last_exit, paths, added, removed)
                }
                Err(_) => (0, 0, None, Vec::new(), 0, 0),
            };

            let live_git = if include_live_git {
                match self.resolve_job_workspace_target(job.id).await {
                    Ok(WorkspaceTarget::Local(ws_dir)) => collect_local_git_diff_stats(&ws_dir).await,
                    _ => None,
                }
            } else {
                None
            };

            let (files_changed, added_lines, removed_lines, diff_files) =
                if let Some((git_files, git_added, git_removed)) = live_git {
                    if !git_files.is_empty() || git_added > 0 || git_removed > 0 {
                        (git_files.len(), git_added, git_removed, git_files)
                    } else {
                        (audit_files.len(), audit_added, audit_removed, audit_files)
                    }
                } else {
                    (audit_files.len(), audit_added, audit_removed, audit_files)
                };

            let is_winner = comparison.winner_job_id == Some(job.id);
            variants.push(ComparisonVariantSummary {
                job,
                variant_label,
                duration_secs,
                files_changed,
                added_lines,
                removed_lines,
                diff_files,
                commands_total,
                commands_failed,
                last_command_exit_code,
                is_winner,
            });
        }

        let overall_status = if comparison.winner_job_id.is_some() {
            "resolved".to_string()
        } else if variants.iter().any(|v| v.job.status.is_active()) {
            "running".to_string()
        } else if !variants.is_empty()
            && variants.iter().all(|v| {
                matches!(
                    v.job.status,
                    JobStatus::Failed | JobStatus::Cancelled
                )
            })
        {
            "failed".to_string()
        } else {
            "ready".to_string()
        };

        Ok(ComparisonDetail {
            comparison,
            variants,
            overall_status,
        })
    }

    pub async fn resume_job(
        self: &Arc<Self>,
        job_id: Uuid,
        req: ResumeJobRequest,
        actor: &ActorContext,
    ) -> Result<Job> {
        let _spend_guard = self.spend_limit_lock.lock().await;
        self.enforce_monthly_spend_limits(actor).await?;

        let existing = self
            .store
            .get_job(job_id)
            .await?
            .ok_or(BurlError::JobNotFound(job_id))?;

        let job_owner = self.resolve_job_owner(&existing, Some(actor)).await;

        self.validate_node_assignment_access(&existing.runner_tags, existing.queue.as_deref(), actor)
            .await?;
        self.scheduler
            .check_queue_capacity(existing.queue.as_deref(), &job_owner)?;

        if existing.status.is_active() {
            return Err(BurlError::InvalidState("job is already active".to_string()));
        }

        if existing.agent != AgentKind::Native {
            return Err(BurlError::InvalidRequest(
                "checkpoint resume is currently supported for native Rust agent jobs".to_string(),
            ));
        }

        let checkpoint = self.store.get_checkpoint(job_id).await?.ok_or_else(|| {
            BurlError::InvalidState("no saved turn checkpoint found for this job".to_string())
        })?;

        let acquire_outcome = self.scheduler.enqueue_checked(
            job_id,
            existing.queue.as_deref(),
            job_owner.clone(),
        )?;

        // Atomic CAS ensures concurrent resume requests cannot double-spawn the same job.
        let updated = match self.store.transition_terminal_job_to_queued(job_id).await {
            Ok(Some(u)) => u,
            Ok(None) => {
                self.scheduler.cancel_queued(job_id);
        self.slurm_cluster.cancel_all_for_burl_job(job_id).await;
                drop(acquire_outcome);
                return Err(BurlError::InvalidState(
                    "job is already active or no longer terminal".to_string(),
                ));
            }
            Err(e) => {
                self.scheduler.cancel_queued(job_id);
        self.slurm_cluster.cancel_all_for_burl_job(job_id).await;
                drop(acquire_outcome);
                return Err(e);
            }
        };
        if let (Some(ref fleet), Some(ref uname)) = (&self.node_fleet, &job_owner.username) {
            fleet
                .register_job_owner_username(job_id, uname.clone())
                .await;
        }

        self.cancelled_jobs.write().await.remove(&job_id);
        self.queued_cancels
            .write()
            .await
            .insert(job_id, CancellationToken::new());

        let _ = self
            .emit_event(
                job_id,
                EventPayload::StatusChanged {
                    from: Some(existing.status),
                    to: JobStatus::Queued,
                    message: Some("Resuming job from saved checkpoint".to_string()),
                },
            )
            .await;
        let _ = self.dashboard_tx.send(DashboardEvent::JobUpdated {
            job: updated.clone(),
        });

        drop(_spend_guard);
        let allow_repo_local = actor.role.can_manage_system();
        let mgr = Arc::clone(self);
        let job_clone = updated.clone();
        tokio::spawn(async move {
            mgr.execute_job(
                job_clone,
                acquire_outcome,
                Some(checkpoint),
                req.prompt,
                HashMap::new(),
                allow_repo_local,
            )
            .await;
        });

        Ok(updated)
    }

    pub async fn list_turn_checkpoints(&self, job_id: Uuid) -> Result<Vec<TurnCheckpointInfo>> {
        let _ = self
            .store
            .get_job(job_id)
            .await?
            .ok_or(BurlError::JobNotFound(job_id))?;
        self.store.list_turn_checkpoints(job_id).await
    }

    pub async fn rewind_job(
        self: &Arc<Self>,
        job_id: Uuid,
        req: RewindJobRequest,
        actor: &ActorContext,
    ) -> Result<Job> {
        let existing = self
            .store
            .get_job(job_id)
            .await?
            .ok_or(BurlError::JobNotFound(job_id))?;

        if existing.status.is_active() {
            return Err(BurlError::InvalidState(
                "cannot rewind an active job; cancel or wait for it to finish first".to_string(),
            ));
        }

        if existing.agent != AgentKind::Native {
            return Err(BurlError::InvalidRequest(
                "turn checkpoint rewind is currently supported for native Rust agent jobs"
                    .to_string(),
            ));
        }

        let (cp_info, cp_json) = self
            .store
            .get_turn_checkpoint(job_id, req.turn)
            .await?
            .ok_or_else(|| {
                BurlError::InvalidState(format!(
                    "no saved checkpoint found for turn {}",
                    req.turn
                ))
            })?;

        let workspace_note = if req.restore_workspace {
            if let Some(tree_sha) = cp_info.git_tree_sha.as_deref() {
                match self.resolve_job_workspace_target(job_id).await? {
                    WorkspaceTarget::Local(ws_dir) => workspace::restore_git_snapshot_local(
                        &ws_dir,
                        cp_info.git_head_sha.as_deref(),
                        tree_sha,
                    )
                    .await?,
                    WorkspaceTarget::RemoteExec(remote_job_id) => {
                        workspace::restore_git_snapshot_remote(
                            self.runner.as_ref(),
                            remote_job_id,
                            cp_info.git_head_sha.as_deref(),
                            tree_sha,
                        )
                        .await?
                    }
                }
            } else {
                "No git snapshot was captured for this turn; restored conversation state only"
                    .to_string()
            }
        } else {
            "Kept current workspace files unchanged".to_string()
        };

        self.store.save_checkpoint(job_id, &cp_json).await?;
        let pruned = self
            .store
            .truncate_turn_checkpoints_after(job_id, req.turn)
            .await?;

        let updated = self
            .store
            .reset_job_telemetry(
                job_id,
                cp_info.turn,
                cp_info.input_tokens,
                cp_info.output_tokens,
                cp_info.estimated_cost_usd,
            )
            .await?;

        let actor_label = actor.display_name.as_str();
        let next_prompt = req
            .prompt
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        let pruned_suffix = if pruned > 0 {
            format!(" (discarded {pruned} later turn snapshot(s))")
        } else {
            String::new()
        };
        let resume_suffix = if next_prompt.is_some() {
            " — resuming with new instruction"
        } else {
            ""
        };
        let _ = self
            .emit_event(
                job_id,
                EventPayload::SystemNotice {
                    level: NoticeLevel::Info,
                    message: format!(
                        "{actor_label} rewound job to Turn {}. {workspace_note}{pruned_suffix}{resume_suffix}",
                        req.turn
                    ),
                },
            )
            .await;

        let _ = self.dashboard_tx.send(DashboardEvent::JobUpdated {
            job: updated.clone(),
        });

        if let Some(prompt) = next_prompt {
            self.resume_job(job_id, ResumeJobRequest { prompt: Some(prompt) }, actor)
                .await
        } else {
            Ok(updated)
        }
    }

    pub async fn pause_job(&self, job_id: Uuid) -> Result<Job> {
        let job = self
            .store
            .get_job(job_id)
            .await?
            .ok_or(BurlError::JobNotFound(job_id))?;

        if job.status != JobStatus::Running {
            return Err(BurlError::InvalidState(format!(
                "cannot pause job in status '{}'",
                job.status
            )));
        }

        let handled_locally = {
            let controls = self.active_controls.read().await;
            if let Some(ctrl) = controls.get(&job_id) {
                let _ = ctrl.pause_tx.send(true);
                true
            } else {
                false
            }
        };

        if !handled_locally {
            if self.store.is_cluster_backed()
                && matches!(
                    job.agent,
                    AgentKind::Native | AgentKind::Acp | AgentKind::Plugin
                )
            {
                self.store
                    .publish_control_command(&ControlCommand::Pause { job_id })
                    .await?;
            } else {
                return Err(BurlError::InvalidRequest(
                    "pause is supported for Native Rust and ACP agent runs".to_string(),
                ));
            }
        }

        self.transition_status(
            job_id,
            Some(JobStatus::Running),
            JobStatus::Paused,
            Some("Paused by user (will hold before next turn/tool)".to_string()),
            None,
            None,
        )
        .await
    }

    pub async fn unpause_job(&self, job_id: Uuid) -> Result<Job> {
        let job = self
            .store
            .get_job(job_id)
            .await?
            .ok_or(BurlError::JobNotFound(job_id))?;

        if job.status != JobStatus::Paused {
            return Err(BurlError::InvalidState(format!(
                "job is not paused (current status: '{}')",
                job.status
            )));
        }

        let handled_locally = {
            let controls = self.active_controls.read().await;
            if let Some(ctrl) = controls.get(&job_id) {
                let _ = ctrl.pause_tx.send(false);
                true
            } else {
                false
            }
        };

        if !handled_locally && self.store.is_cluster_backed() {
            self.store
                .publish_control_command(&ControlCommand::Unpause { job_id })
                .await?;
        }

        self.transition_status(
            job_id,
            Some(JobStatus::Paused),
            JobStatus::Running,
            Some("Resumed by user".to_string()),
            None,
            None,
        )
        .await
    }

    pub async fn steer_job(
        &self,
        job_id: Uuid,
        req: SteerJobRequest,
        actor: &ActorContext,
    ) -> Result<Job> {
        let message = req.message.trim().to_string();
        if message.is_empty() {
            return Err(BurlError::InvalidRequest(
                "steering message cannot be empty".to_string(),
            ));
        }

        let job = self
            .store
            .get_job(job_id)
            .await?
            .ok_or(BurlError::JobNotFound(job_id))?;

        if !job.status.is_active() {
            return Err(BurlError::InvalidState(
                "cannot steer a finished job; use Resume or Retry instead".to_string(),
            ));
        }

        let local_tx = {
            let controls = self.active_controls.read().await;
            controls.get(&job_id).map(|c| c.steer_tx.clone())
        };

        if let Some(tx) = local_tx {
            tx.send(message.clone())
                .await
                .map_err(|_| BurlError::InvalidState("agent steering channel closed".to_string()))?;
        } else if self.store.is_cluster_backed()
            && matches!(
                job.agent,
                AgentKind::Native | AgentKind::Acp | AgentKind::Plugin
            )
        {
            self.store
                .publish_control_command(&ControlCommand::Steer {
                    job_id,
                    message: message.clone(),
                    actor_id: actor.user_id,
                    actor_name: Some(actor.display_name.clone()),
                })
                .await?;
        } else {
            return Err(BurlError::InvalidRequest(
                "mid-run steering is supported for Native Rust and ACP agent runs".to_string(),
            ));
        }

        let _ = self
            .emit_event(
                job_id,
                EventPayload::SteeringInjected {
                    message,
                    actor_id: actor.user_id,
                    actor_name: Some(actor.display_name.clone()),
                },
            )
            .await;

        self.store
            .get_job(job_id)
            .await?
            .ok_or(BurlError::JobNotFound(job_id))
    }

    pub async fn resolve_approval(
        &self,
        job_id: Uuid,
        request_id: String,
        req: ApprovalDecisionRequest,
        actor: &ActorContext,
    ) -> Result<Job> {
        let local_sender = {
            let mut map = self.pending_approvals.write().await;
            map.remove(&(job_id, request_id.clone()))
        };

        let job = self
            .store
            .get_job(job_id)
            .await?
            .ok_or(BurlError::JobNotFound(job_id))?;

        if let Some(sender) = local_sender {
            let _ = sender.send(ApprovalDecision {
                approved: req.approved,
                note: req.note.clone(),
            });
        } else if self.store.is_cluster_backed() && job.status == JobStatus::WaitingForInput {
            self.store
                .publish_control_command(&ControlCommand::ResolveApproval {
                    job_id,
                    request_id: request_id.clone(),
                    approved: req.approved,
                    note: req.note.clone(),
                    actor_id: actor.user_id,
                    actor_name: Some(actor.display_name.clone()),
                })
                .await?;
        } else {
            return Err(BurlError::InvalidState(format!(
                "no pending approval request '{request_id}'"
            )));
        }

        let _ = self
            .emit_event(
                job_id,
                EventPayload::ApprovalResolved {
                    request_id,
                    approved: req.approved,
                    note: req.note,
                    actor_id: actor.user_id,
                    actor_name: Some(actor.display_name.clone()),
                },
            )
            .await;

        if job.status == JobStatus::WaitingForInput {
            return self
                .transition_status(
                    job_id,
                    Some(JobStatus::WaitingForInput),
                    JobStatus::Running,
                    Some(if req.approved {
                        "Approval granted; continuing execution".to_string()
                    } else {
                        "Approval denied; notifying agent".to_string()
                    }),
                    None,
                    None,
                )
                .await;
        }

        Ok(job)
    }

    async fn register_control(
        &self,
        job_id: Uuid,
        require_approval: bool,
    ) -> (AgentControl, mpsc::Receiver<ApprovalRequest>, Arc<PolicyEngine>) {
        let cancel = CancellationToken::new();
        let (pause_tx, pause_rx) = watch::channel(false);
        let (steer_tx, steer_rx) = mpsc::channel::<String>(32);
        let (approval_tx, approval_rx) = mpsc::channel::<ApprovalRequest>(16);
        let policy = self.settings.policy_engine().await;

        self.active_controls.write().await.insert(
            job_id,
            ActiveControl {
                cancel: cancel.clone(),
                pause_tx,
                steer_tx,
            },
        );

        (
            AgentControl {
                cancel,
                pause_rx,
                steer_rx,
                approval_tx,
                require_approval,
                policy: Arc::clone(&policy),
            },
            approval_rx,
            policy,
        )
    }

    async fn handle_approval_request(&self, job_id: Uuid, req: ApprovalRequest) {
        let _ = self
            .emit_event(
                job_id,
                EventPayload::ApprovalRequested {
                    request_id: req.request_id.clone(),
                    tool: req.tool.clone(),
                    title: req.title.clone(),
                    input: req.input.clone(),
                },
            )
            .await;

        self.pending_approvals
            .write()
            .await
            .insert((job_id, req.request_id.clone()), req.reply_tx);

        if let Ok(updated) = self
            .transition_status(
                job_id,
                Some(JobStatus::Running),
                JobStatus::WaitingForInput,
                Some(format!("Awaiting approval: {}", req.title)),
                None,
                None,
            )
            .await
        {
            self.notifier.notify_approval_requested(
                &updated,
                &req.request_id,
                &req.tool,
                &req.title,
            );
        }
    }

    async fn execute_job(
        self: Arc<Self>,
        job: Job,
        acquire_outcome: AcquireOutcome,
        resume_checkpoint: Option<String>,
        followup_prompt: Option<String>,
        extra_env: HashMap<String, String>,
        allow_repo_local: bool,
    ) {
        let job_id = job.id;
        info!(job_id = %job_id, agent = %job.agent, resuming = resume_checkpoint.is_some(), "starting job execution");

        let queued_cancel = {
            let mut map = self.queued_cancels.write().await;
            map.entry(job_id)
                .or_insert_with(CancellationToken::new)
                .clone()
        };

        // Enforce global + per-queue + per-user concurrency caps with fair-use queueing and cancellation-aware waiting
        let _concurrency_permit = match acquire_outcome {
            AcquireOutcome::Immediate(permit) => permit,
            AcquireOutcome::Queued {
                rx,
                queue,
                queue_position,
                user_active,
                user_limit,
                queue_active,
                queue_limit,
                global_active,
                global_limit,
                fair_scheduling,
            } => {
                let mut reasons = Vec::new();
                if let Some(ulim) = user_limit {
                    reasons.push(format!("user active: {user_active}/{ulim}"));
                }
                if let Some(qlim) = queue_limit {
                    reasons.push(format!("queue '{queue}' active: {queue_active}/{qlim}"));
                }
                if let Some(glim) = global_limit {
                    reasons.push(format!("global active: {global_active}/{glim}"));
                }
                let queue_mode = if fair_scheduling {
                    "fair-use queue"
                } else {
                    "FIFO queue"
                };
                let detail = if reasons.is_empty() {
                    format!(
                        "Queued in '{queue}' (position #{queue_position}, {queue_mode}): waiting for an open execution slot"
                    )
                } else {
                    format!(
                        "Queued in '{queue}' (position #{queue_position}, {queue_mode}): waiting for an open execution slot ({})",
                        reasons.join(", ")
                    )
                };
                let _ = self
                    .emit_event(
                        job_id,
                        EventPayload::SystemNotice {
                            level: NoticeLevel::Info,
                            message: detail,
                        },
                    )
                    .await;

                tokio::select! {
                    _ = queued_cancel.cancelled() => {
                        self.scheduler.cancel_queued(job_id);
        self.slurm_cluster.cancel_all_for_burl_job(job_id).await;
                        self.queued_cancels.write().await.remove(&job_id);
                        self.cancelled_jobs.write().await.remove(&job_id);
                        let _ = self
                            .transition_status(
                                job_id,
                                Some(JobStatus::Queued),
                                JobStatus::Cancelled,
                                Some("Cancelled while queued".to_string()),
                                None,
                                None,
                            )
                            .await;
                        return;
                    }
                    permit = rx => {
                        match permit {
                            Ok(p) => p,
                            Err(_) => {
                                self.queued_cancels.write().await.remove(&job_id);
                                self.cancelled_jobs.write().await.remove(&job_id);
                                let _ = self
                                    .transition_status(
                                        job_id,
                                        Some(JobStatus::Queued),
                                        JobStatus::Cancelled,
                                        Some("Cancelled while queued".to_string()),
                                        None,
                                        None,
                                    )
                                    .await;
                                return;
                            }
                        }
                    }
                }
            }
        };
        self.queued_cancels.write().await.remove(&job_id);

        if self.is_cancelled(job_id).await {
            self.cancelled_jobs.write().await.remove(&job_id);
            let _ = self
                .transition_status(
                    job_id,
                    Some(JobStatus::Queued),
                    JobStatus::Cancelled,
                    Some("Cancelled before provisioning".to_string()),
                    None,
                    None,
                )
                .await;
            return;
        }

        if let Err(e) = self
            .transition_status(
                job_id,
                Some(JobStatus::Queued),
                JobStatus::Provisioning,
                Some(format!("Provisioning workspace for {}", job.repo_path)),
                None,
                None,
            )
            .await
        {
            error!(job_id = %job_id, error = %e, "failed transitioning to provisioning");
            return;
        }

        let existing_ws = if resume_checkpoint.is_some() {
            job.workspace_path
                .as_ref()
                .map(PathBuf::from)
                .filter(|p| p.exists())
                .map(|path| WorkspaceHandle {
                    job_id,
                    path,
                    repo_root: Some(PathBuf::from(&job.repo_path)),
                    base_branch: job.base_branch.clone(),
                    branch: job.worktree_branch.clone(),
                    is_worktree: job.worktree_branch.is_some(),
                    note: Some("Reusing existing job workspace for checkpoint resume.".to_string()),
                })
        } else {
            None
        };

        let handle = match existing_ws {
            Some(h) => h,
            None => {
                let run_spec = RunSpec {
                    job_id,
                    repo_path: PathBuf::from(&job.repo_path),
                    base_branch: job.base_branch.clone(),
                    owner_user_id: job.created_by,
                    isolated_clone: self.local_sandbox_active() || self.multi_user_mode,
                };

                match self.runner.provision(&run_spec).await {
                    Ok(h) => {
                        // In K8s mode with a shared RWX PVC, seed the isolated job subpath from
                        // local project/cached repository directories so agent Pods receive the
                        // project's files (including uploaded files) on an isolated git branch.
                        if self.runner_name == "k8s-pod" && !repos::is_remote_git_url(&job.repo_path)
                        {
                            if let Some(ref pvc_mount) = self.k8s_pvc_mount_path {
                                let src = Path::new(&job.repo_path);
                                if src.is_dir() {
                                    let job_dir = pvc_mount.join(workspace_subpath_for_job(job_id));
                                    let remote_origin = if let Some(pid) = job.project_id {
                                        self.store
                                            .get_project(pid)
                                            .await
                                            .ok()
                                            .flatten()
                                            .and_then(|p| p.repo_url)
                                    } else {
                                        crate::projects::detect_git_remote_origin(src).await
                                    };
                                    let branch_name = h
                                        .branch
                                        .clone()
                                        .unwrap_or_else(|| format!("burl/{}", &job_id.simple().to_string()[..8]));
                                    if let Err(e) =
                                        crate::projects::seed_k8s_pvc_workspace_from_local_repo(
                                            src,
                                            &job_dir,
                                            job.base_branch.as_deref(),
                                            &branch_name,
                                            remote_origin.as_deref(),
                                        )
                                        .await
                                    {
                                        self.fail_job_with_notice(
                                            job_id,
                                            Some(JobStatus::Provisioning),
                                            "Project workspace seeding failed",
                                            &e.to_string(),
                                        )
                                        .await;
                                        return;
                                    }
                                }
                            }
                        }
                        h
                    }
                    Err(e) => {
                        self.fail_job_with_notice(
                            job_id,
                            Some(JobStatus::Provisioning),
                            "Workspace provisioning failed",
                            &e.to_string(),
                        )
                        .await;
                        return;
                    }
                }
            }
        };

        if let Some(note) = &handle.note {
            let _ = self
                .emit_event(
                    job_id,
                    EventPayload::SystemNotice {
                        level: NoticeLevel::Info,
                        message: note.clone(),
                    },
                )
                .await;
        }

        let _ = self
            .store
            .update_job_workspace(
                job_id,
                &handle.path.display().to_string(),
                handle.branch.as_deref(),
            )
            .await;

        if let Ok(Some(refreshed)) = self.store.get_job(job_id).await {
            if refreshed.assigned_node_id.is_some() {
                let _ = self
                    .dashboard_tx
                    .send(DashboardEvent::JobUpdated { job: refreshed });
            }
        }

        {
            let mut ws = self.workspaces.write().await;
            ws.insert(job_id, handle.clone());
        }

        match job.agent {
            AgentKind::Acp => {
                self.execute_acp_job(&job, &handle, &extra_env, None).await;
            }
            AgentKind::Native => {
                self.execute_native_job(
                    &job,
                    &handle,
                    resume_checkpoint,
                    followup_prompt,
                    &extra_env,
                )
                .await;
            }
            AgentKind::Plugin => {
                let plugin_id = job.runtime_plugin_id.as_deref().unwrap_or("");
                let resolved = self
                    .settings
                    .resolve_runtime_plugin(plugin_id, Some(&handle.path), allow_repo_local)
                    .await;
                let Some(plugin) = resolved else {
                    self.fail_job_with_notice(
                        job_id,
                        Some(JobStatus::Provisioning),
                        "Runtime plugin not found",
                        &format!("Runtime plugin '{plugin_id}' is no longer registered"),
                    )
                    .await;
                    self.evict_finished_job_memory(job_id).await;
                    return;
                };
                if plugin.def.protocol == RuntimePluginProtocol::Acp {
                    self.execute_acp_job(&job, &handle, &extra_env, Some(plugin))
                        .await;
                } else {
                    self.execute_cli_job(&job, &handle, &extra_env, Some(plugin), allow_repo_local)
                        .await;
                }
            }
            _ => {
                self.execute_cli_job(&job, &handle, &extra_env, None, allow_repo_local)
                    .await;
            }
        }

        // For jobs executed on a remote compute node, sync a git bundle back to the control plane
        // so diffs, file viewing, and Apply-to-Project keep working even if the node disconnects.
        if let Some(ref fleet) = self.node_fleet {
            if fleet.is_job_assigned(job_id).await {
                if let Err(e) = fleet.sync_job_bundle(job_id).await {
                    warn!(job_id = %job_id, error = %e, "post-job git bundle sync from remote node failed");
                }
                fleet.release_job_slot(job_id).await;
            }
        }

        self.evict_finished_job_memory(job_id).await;
        info!(job_id = %job_id, "job execution finished");
    }

    async fn execute_acp_job(
        self: &Arc<Self>,
        job: &Job,
        handle: &WorkspaceHandle,
        job_extra_env: &HashMap<String, String>,
        plugin: Option<ResolvedRuntimePlugin>,
    ) {
        let job_id = job.id;
        let (control, mut approval_rx, policy) =
            self.register_control(job_id, job.require_approval).await;

        let status_msg = match plugin.as_ref() {
            Some(p) => format!("ACP plugin '{}' session running", p.def.display_name),
            None => "ACP agent session running".to_string(),
        };
        let _ = self
            .transition_status(
                job_id,
                Some(JobStatus::Provisioning),
                JobStatus::Running,
                Some(status_msg),
                None,
                None,
            )
            .await;

        let (tx, mut rx) = mpsc::channel::<EventPayload>(256);
        let job_clone = job.clone();
        let ws_path = handle.path.clone();
        let runtime_cfg = if plugin.is_none() {
            self.settings.resolve_runtime_config(AgentKind::Acp).await
        } else {
            None
        };
        let auth_env = self
            .provider_auth
            .prepare_job_auth(
                job.agent,
                job.runtime_plugin_id.as_deref(),
                job.created_by,
                false,
            )
            .await;
        let auth_subpath = auth_env.auth_subpath.clone();
        let auth_env_vars = auth_env.env_vars;
        let mut job_env_clone = job_extra_env.clone();
        self.inject_container_exec_env(job_id, &mut job_env_clone)
            .await;
        self.inject_job_spawn_env(job, &mut job_env_clone).await;
        self.inject_slurm_tools_env(job_id, &mut job_env_clone)
            .await;
        let acp_sandbox_runner = if self.local_sandbox_active() {
            self.local_runner.clone()
        } else {
            None
        };
        let acp_user_home = if acp_sandbox_runner.is_some() {
            if self.ephemeral_job_home {
                let d = self
                    .layout
                    .worktrees_dir()
                    .join(".sandbox-homes")
                    .join(job_id.to_string());
                let _ = burl_core::ensure_private_dir(&d);
                Some(d)
            } else {
                self.resolve_user_home_dir(job.created_by).ok()
            }
        } else {
            None
        };
        let acp_task = tokio::spawn(async move {
            let (bin_ov, extra_args, runtime_env) = if let Some(p) = plugin {
                let args = burl_agent::plugin::render_acp_plugin_args(&p.def, &job_clone, &ws_path)?;
                let mut env_map = std::collections::BTreeMap::new();
                for (k, v) in p.def.env_vars {
                    if !burl_core::is_blocked_child_env(&k) {
                        env_map.insert(k, v);
                    }
                }
                for (k, v) in p.secret_env_vars {
                    if !burl_core::is_blocked_child_env(&k) {
                        env_map.insert(k, v);
                    }
                }
                let bin = job_clone
                    .command_override
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| Some(p.def.binary.clone()));
                (bin, args, env_map)
            } else {
                match runtime_cfg {
                    Some(c) => (c.binary_path, c.extra_args, c.env_vars),
                    None => (None, Vec::new(), std::collections::BTreeMap::new()),
                }
            };
            let mut extra_env = auth_env_vars;
            for (k, v) in runtime_env {
                if !burl_core::is_blocked_child_env(&k) {
                    extra_env.insert(k, v);
                }
            }
            for (k, v) in job_env_clone {
                if !burl_core::is_blocked_child_env(&k) {
                    extra_env.insert(k, v);
                }
            }
            let sandbox_exec = if let (Some(lr), Some(home_dir)) = (acp_sandbox_runner, acp_user_home) {
                let cmd_override = job_clone.command_override.as_deref().or(bin_ov.as_deref());
                let (prog, mut prog_args) =
                    burl_agent::acp::resolve_acp_command(cmd_override).ok_or_else(|| {
                        BurlError::Agent(
                            "No ACP-capable agent CLI found (install `agy` or `opencode`, or set command_override / BURL_ACP_CMD)"
                                .to_string(),
                        )
                    })?;
                prog_args.extend(extra_args.iter().cloned());
                let env_for_bwrap: HashMap<String, String> = extra_env
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                let launch = LaunchSpec {
                    program: prog,
                    args: prog_args,
                    env: env_for_bwrap,
                    cwd: ws_path.clone(),
                };
                lr.wrap_workspace_command(&ws_path, &home_dir, &launch, false)?
            } else {
                None
            };
            burl_agent::acp::run_acp_job_with_config(
                &job_clone,
                ws_path,
                bin_ov.as_deref(),
                &extra_args,
                &extra_env,
                tx,
                control,
                sandbox_exec,
            )
            .await
        });

        let mut tracker = CliEventAuditTracker::new(
            job.clone(),
            handle.path.display().to_string(),
            Arc::clone(&policy),
        );
        let mut events_open = true;
        let mut approvals_open = true;
        while events_open || approvals_open {
            tokio::select! {
                ev = rx.recv(), if events_open => {
                    match ev {
                        Some(payload) => {
                            match self.emit_event(job_id, payload).await {
                                Ok(saved) => {
                                    if let Some(entry) = tracker.observe(saved.seq, &saved.payload) {
                                        self.persist_audit_entry(job_id, entry).await;
                                    }
                                }
                                Err(e) => {
                                    warn!(job_id = %job_id, error = %e, "failed to persist ACP event");
                                }
                            }
                        }
                        None => events_open = false,
                    }
                }
                req = approval_rx.recv(), if approvals_open => {
                    match req {
                        Some(approval) => {
                            self.handle_approval_request(job_id, approval).await;
                        }
                        None => approvals_open = false,
                    }
                }
            }
        }

        let res = acp_task.await;
        if let Some(ref sp) = auth_subpath {
            self.provider_auth
                .sync_after_job(
                    job.agent,
                    job.runtime_plugin_id.as_deref(),
                    sp,
                    job.created_by,
                    job.created_by_name.clone(),
                )
                .await;
        }
        reconcile_workspace_git_changes(&self.audit, job, &handle.path, &policy, &HashSet::new())
            .await;
        self.finalize_structured_run(job_id, res).await;
    }

    /// Authenticates and attaches a headless `burl worker` WebSocket connection to an
    /// active remote Native job. Tokens are verified in constant time and single-use.
    pub async fn attach_worker_bridge(
        &self,
        job_id: Uuid,
        token: &str,
    ) -> Result<WorkerBridgeAttached> {
        let candidate_hash = sha256_hex(token.as_bytes());
        let mut sessions = self.worker_sessions.write().await;
        let Some(entry) = sessions.get_mut(&job_id) else {
            return Err(BurlError::InvalidState(
                "no active worker bridge session for job".to_string(),
            ));
        };
        if !constant_time_eq(candidate_hash.as_bytes(), entry.token_hash.as_bytes()) {
            return Err(BurlError::InvalidRequest("invalid worker token".to_string()));
        }
        entry.pending.take().ok_or_else(|| {
            BurlError::InvalidState("worker bridge already attached for this job".to_string())
        })
    }

    fn generate_worker_token(&self) -> Result<String> {
        let tok = crate::auth::generate_random_token(32)?;
        self.redactor.register_secret(&tok);
        Ok(tok)
    }

    async fn fail_job_with_notice(
        &self,
        job_id: Uuid,
        from: Option<JobStatus>,
        status_message: &str,
        error_detail: &str,
    ) {
        self.metrics.inc_runner_error();
        let _ = self
            .emit_event(
                job_id,
                EventPayload::SystemNotice {
                    level: NoticeLevel::Error,
                    message: error_detail.to_string(),
                },
            )
            .await;
        let _ = self
            .transition_status(
                job_id,
                from,
                JobStatus::Failed,
                Some(status_message.to_string()),
                None,
                Some(error_detail),
            )
            .await;
    }

    async fn persist_audit_entry(&self, job_id: Uuid, entry: TrackedAuditEntry) {
        match entry {
            TrackedAuditEntry::Command(cmd) => {
                if let Err(e) = self.audit.record_command(cmd).await {
                    warn!(job_id = %job_id, error = %e, "failed to record command audit");
                }
            }
            TrackedAuditEntry::FileChange(fc) => {
                if let Err(e) = self.audit.record_file_change(fc).await {
                    warn!(job_id = %job_id, error = %e, "failed to record file audit");
                }
            }
        }
    }

    async fn execute_native_job(
        self: &Arc<Self>,
        job: &Job,
        handle: &WorkspaceHandle,
        resume_checkpoint: Option<String>,
        followup_prompt: Option<String>,
        job_extra_env: &HashMap<String, String>,
    ) {
        let job_id = job.id;
        let (control, mut approval_rx, policy) =
            self.register_control(job_id, job.require_approval).await;

        let mut routing_override = self
            .settings
            .resolve_native_routing(job.model.as_deref(), job.orchestrator_model.as_deref())
            .await;
        if let (Some(ref mut r), Some(sp)) = (
            routing_override.as_mut(),
            job.system_prompt
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
        ) {
            r.custom_system_prompt = Some(sp.to_string());
            r.system_prompt_replace = job.system_prompt_replace;
        }
        let mcp_servers = self
            .settings
            .resolve_enabled_mcp_servers()
            .await
            .unwrap_or_default();

        let is_remote_node = self.is_remote_node_job(job_id).await;
        let is_local_sandboxed = self.local_sandbox_active() && !is_remote_node;
        let use_worker_bridge = self.is_containerized_runner()
            || self.runner_name == "slurm"
            || is_remote_node
            || is_local_sandboxed
            || std::env::var("BURL_NATIVE_WORKER_MODE")
                .ok()
                .is_some_and(|v| matches!(v.trim(), "subprocess" | "remote"));

        let (tx, mut rx) = mpsc::channel::<NativeRuntimeUpdate>(256);

        let native_task: tokio::task::JoinHandle<Result<()>> = if use_worker_bridge {
            let routing = match routing_override
                .or_else(|| detect_native_routing(job.model.as_deref()))
            {
                Some(r) => r,
                None => {
                    let msg = "Native Rust agent requires a configured Model Provider in Settings or ANTHROPIC_API_KEY / OPENAI_API_KEY / BURL_LLM_BASE_URL".to_string();
                    self.finalize_structured_run(job_id, Ok(Err(BurlError::Agent(msg))))
                        .await;
                    return;
                }
            };

            let worker_token = match self.generate_worker_token() {
                Ok(tok) => tok,
                Err(e) => {
                    self.finalize_structured_run(job_id, Ok(Err(e))).await;
                    return;
                }
            };
            let token_hash = sha256_hex(worker_token.as_bytes());
            let (server_cmd_tx, server_cmd_rx) = mpsc::channel::<ServerToWorker>(64);
            let (finished_tx, finished_rx) = oneshot::channel::<std::result::Result<(), String>>();

            let init_msg = ServerToWorker::Init {
                job: Box::new(job.clone()),
                existing_checkpoint: resume_checkpoint,
                followup_prompt,
                routing: Box::new(routing),
                policy_rules: policy.rules().to_vec(),
                require_approval: job.require_approval,
                extra_env: job_extra_env.clone(),
                mcp_servers: mcp_servers.clone(),
            };

            // Forward local/cluster HITL control channels (pause, steer, cancel) over WS bridge
            let mut pause_rx = control.pause_rx;
            let mut steer_rx = control.steer_rx;
            let cancel_tok = control.cancel.clone();
            let approval_tx_bridge = control.approval_tx;
            let cmd_tx_fwd = server_cmd_tx.clone();
            let fwd_handle = tokio::spawn(async move {
                loop {
                    tokio::select! {
                        _ = cancel_tok.cancelled() => {
                            let _ = cmd_tx_fwd.send(ServerToWorker::Cancel).await;
                            break;
                        }
                        changed = pause_rx.changed() => {
                            if changed.is_err() {
                                break;
                            }
                            let paused = *pause_rx.borrow();
                            let frame = if paused { ServerToWorker::Pause } else { ServerToWorker::Unpause };
                            if cmd_tx_fwd.send(frame).await.is_err() {
                                break;
                            }
                        }
                        steered = steer_rx.recv() => {
                            match steered {
                                Some(message) => {
                                    if cmd_tx_fwd.send(ServerToWorker::Steer { message }).await.is_err() {
                                        break;
                                    }
                                }
                                None => break,
                            }
                        }
                    }
                }
            });

            {
                let mut sessions = self.worker_sessions.write().await;
                sessions.insert(
                    job_id,
                    WorkerSessionEntry {
                        token_hash,
                        pending: Some(WorkerBridgeAttached {
                            init: init_msg,
                            update_tx: tx,
                            approval_tx: approval_tx_bridge,
                            server_cmd_rx,
                            finished_tx,
                        }),
                    },
                );
            }

            let status_note = if is_remote_node {
                "Native Rust agent running on remote compute node".to_string()
            } else if is_local_sandboxed {
                format!(
                    "Native Rust agent running in local {} namespace sandbox",
                    self.local_sandbox_kind()
                )
            } else {
                match self.runner_name {
                    "k8s-pod" => "Native Rust agent worker Pod running".to_string(),
                    "container" => "Native Rust agent container worker running".to_string(),
                    "docker" => "Native Rust agent Docker worker running".to_string(),
                    "podman" => "Native Rust agent Podman worker running".to_string(),
                    _ => "Native Rust agent headless worker running".to_string(),
                }
            };
            let _ = self
                .transition_status(
                    job_id,
                    Some(JobStatus::Provisioning),
                    JobStatus::Running,
                    Some(status_note),
                    None,
                    None,
                )
                .await;

            let mgr = Arc::clone(self);
            let handle_clone = handle.clone();
            let extra_env_clone = job_extra_env.clone();
            let control_url = self.control_plane_url_for_job(job_id).await;
            let worker_token_cleanup = worker_token.clone();
            let job_owner_id = job.created_by;
            let job_for_spawn_env = job.clone();
            tokio::spawn(async move {
                let res = if mgr.is_containerized_runner() || is_remote_node || is_local_sandboxed {
                    let mut env_vars = HashMap::new();
                    for (k, v) in &extra_env_clone {
                        if !burl_core::is_blocked_child_env(k) {
                            env_vars.insert(k.clone(), v.clone());
                        }
                    }
                    mgr.inject_user_home_env(job_owner_id, &mut env_vars);
                    env_vars.insert("BURL_CONTROL_PLANE_URL".to_string(), control_url);
                    env_vars.insert("BURL_JOB_ID".to_string(), job_id.to_string());
                    env_vars.insert("BURL_WORKER_TOKEN".to_string(), worker_token);
                    mgr.inject_worker_tls_env(&mut env_vars);
                    mgr.inject_container_exec_env(job_id, &mut env_vars).await;
                    mgr.inject_job_spawn_env(&job_for_spawn_env, &mut env_vars)
                        .await;
                    mgr.inject_slurm_tools_env(job_id, &mut env_vars).await;
                    env_vars.insert(
                        "BURL_WORKSPACE_DIR".to_string(),
                        handle_clone.path.display().to_string(),
                    );
                    let worker_program = if is_local_sandboxed {
                        std::env::current_exe()
                            .map(|p| p.display().to_string())
                            .unwrap_or_else(|_| "burl".to_string())
                    } else {
                        "burl".to_string()
                    };
                    let launch_spec = LaunchSpec {
                        program: worker_program,
                        args: vec!["worker".to_string()],
                        env: env_vars,
                        cwd: handle_clone.path.clone(),
                    };
                    match mgr.runner.start(&handle_clone, launch_spec).await {
                        Ok(mut running) => {
                            let mut diag_tail = String::new();
                            let drain_task = tokio::spawn(async move {
                                while let Some(chunk) = running.output_rx.recv().await {
                                    if diag_tail.len() < 2048 {
                                        diag_tail.push_str(&chunk.line);
                                        diag_tail.push('\n');
                                    }
                                }
                                diag_tail
                            });
                            let outcome = tokio::select! {
                                fin = finished_rx => {
                                    match fin {
                                        Ok(Ok(())) => Ok(()),
                                        Ok(Err(e)) => Err(BurlError::Agent(e)),
                                        Err(_) => Err(BurlError::Agent("worker bridge disconnected before completion".to_string())),
                                    }
                                }
                                exit = running.exit_rx => {
                                    let diag = drain_task.await.unwrap_or_default();
                                    match exit {
                                        Ok(Ok(Some(0))) => Ok(()),
                                        Ok(Ok(code)) => Err(BurlError::Agent(format!(
                                            "burl worker container/Pod exited with code {:?}{}",
                                            code,
                                            if diag.trim().is_empty() { String::new() } else { format!(": {}", diag.trim()) }
                                        ))),
                                        Ok(Err(e)) => Err(e),
                                        Err(_) => Err(BurlError::Agent("worker container/Pod exit monitor dropped".to_string())),
                                    }
                                }
                            };
                            outcome
                        }
                        Err(e) => Err(e),
                    }
                } else {
                    // Isolated local subprocess worker mode (`BURL_NATIVE_WORKER_MODE=subprocess`)
                    let exe = std::env::current_exe().map_err(|e| {
                        BurlError::Agent(format!("failed to locate burl binary: {e}"))
                    })?;
                    let mut cmd = tokio::process::Command::new(exe);
                    burl_core::scrub_std_command_env(cmd.as_std_mut());
                    for key in burl_core::DANGEROUS_CHILD_ENV_VARS {
                        cmd.env_remove(key);
                    }
                    cmd.args([
                        "worker",
                        "--control-plane-url",
                        &control_url,
                        "--job-id",
                        &job_id.to_string(),
                        "--workspace",
                        &handle_clone.path.display().to_string(),
                    ])
                    .env("BURL_WORKER_TOKEN", worker_token)
                    .kill_on_drop(true)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped());
                    let mut exec_env = HashMap::new();
                    mgr.inject_container_exec_env(job_id, &mut exec_env).await;
                    mgr.inject_job_spawn_env(&job_for_spawn_env, &mut exec_env)
                        .await;
                    mgr.inject_slurm_tools_env(job_id, &mut exec_env).await;
                    for (k, v) in exec_env {
                        cmd.env(k, v);
                    }
                    let mut child = cmd.spawn().map_err(|e| {
                        BurlError::Agent(format!("failed to spawn burl worker subprocess: {e}"))
                    })?;
                    let stdout_drain = child.stdout.take().map(|mut s| {
                        tokio::spawn(async move {
                            let _ = tokio::io::copy(&mut s, &mut tokio::io::sink()).await;
                        })
                    });
                    let stderr_drain = child.stderr.take().map(|mut s| {
                        tokio::spawn(async move {
                            let _ = tokio::io::copy(&mut s, &mut tokio::io::sink()).await;
                        })
                    });
                    let outcome = tokio::select! {
                        fin = finished_rx => {
                            if tokio::time::timeout(Duration::from_secs(5), child.wait()).await.is_err() {
                                let _ = child.kill().await;
                                let _ = child.wait().await;
                            }
                            match fin {
                                Ok(Ok(())) => Ok(()),
                                Ok(Err(e)) => Err(BurlError::Agent(e)),
                                Err(_) => Err(BurlError::Agent("worker bridge disconnected before completion".to_string())),
                            }
                        }
                        status = child.wait() => {
                            match status {
                                Ok(st) if st.success() => Ok(()),
                                Ok(st) => Err(BurlError::Agent(format!("burl worker exited with status {st}"))),
                                Err(e) => Err(BurlError::Agent(format!("burl worker wait error: {e}"))),
                            }
                        }
                    };
                    if let Some(t) = stdout_drain {
                        t.abort();
                    }
                    if let Some(t) = stderr_drain {
                        t.abort();
                    }
                    outcome
                };
                fwd_handle.abort();
                mgr.worker_sessions.write().await.remove(&job_id);
                mgr.redactor.unregister_secret(&worker_token_cleanup);
                res
            })
        } else {
            let _ = self
                .transition_status(
                    job_id,
                    Some(JobStatus::Provisioning),
                    JobStatus::Running,
                    Some("Native Rust agent loop running".to_string()),
                    None,
                    None,
                )
                .await;

            let job_clone = job.clone();
            let ws_path = handle.path.clone();
            let mut extra_env_clone = job_extra_env.clone();
            self.inject_container_exec_env(job_id, &mut extra_env_clone)
                .await;
            self.inject_job_spawn_env(&job_clone, &mut extra_env_clone)
                .await;
            self.inject_slurm_tools_env(job_id, &mut extra_env_clone)
                .await;
            tokio::spawn(async move {
                burl_agent::native::run_native_job_with_mcp_and_env(
                    &job_clone,
                    ws_path,
                    resume_checkpoint,
                    followup_prompt,
                    routing_override,
                    mcp_servers,
                    extra_env_clone,
                    tx,
                    control,
                )
                .await
            })
        };

        let mut tool_seq_by_call_id: HashMap<String, i64> = HashMap::new();
        let mut recorded_files: HashSet<(String, Option<String>)> = HashSet::new();
        let mut updates_open = true;
        let mut approvals_open = true;
        while updates_open || approvals_open {
            tokio::select! {
                upd = rx.recv(), if updates_open => {
                    match upd {
                        Some(NativeRuntimeUpdate::Event(payload)) => {
                            match self.emit_event(job_id, payload).await {
                                Ok(saved) => {
                                    if let EventPayload::ToolCallStarted {
                                        call_id: Some(ref cid),
                                        ..
                                    } = saved.payload
                                    {
                                        tool_seq_by_call_id.insert(cid.clone(), saved.seq as i64);
                                    }
                                }
                                Err(e) => {
                                    warn!(job_id = %job_id, error = %e, "failed to persist native agent event");
                                }
                            }
                        }
                        Some(NativeRuntimeUpdate::Checkpoint(cp_json)) => {
                            let safe_cp = serde_json::from_str::<serde_json::Value>(&cp_json)
                                .map(|val| self.redactor.redact_json(val).to_string())
                                .unwrap_or_else(|_| self.redactor.redact_str(&cp_json));
                            if let Err(e) = self.store.save_checkpoint(job_id, &safe_cp).await {
                                warn!(job_id = %job_id, error = %e, "failed to save turn checkpoint");
                            }
                            if let Some(meta) = parse_turn_checkpoint_metadata(&safe_cp) {
                                if meta.turn > 0 {
                                    let snapshot = match self.resolve_job_workspace_target(job_id).await {
                                        Ok(WorkspaceTarget::Local(ws_dir)) => {
                                            workspace::capture_git_snapshot_local(
                                                &ws_dir,
                                                job_id,
                                                meta.turn,
                                            )
                                            .await
                                        }
                                        Ok(WorkspaceTarget::RemoteExec(remote_job_id)) => {
                                            workspace::capture_git_snapshot_remote(
                                                self.runner.as_ref(),
                                                remote_job_id,
                                                meta.turn,
                                            )
                                            .await
                                        }
                                        Err(_) => None,
                                    };
                                    let cp_record = NewTurnCheckpoint {
                                        job_id,
                                        turn: meta.turn,
                                        checkpoint_json: &safe_cp,
                                        git_head_sha: snapshot
                                            .as_ref()
                                            .and_then(|s| s.head_sha.as_deref()),
                                        git_tree_sha: snapshot
                                            .as_ref()
                                            .map(|s| s.tree_sha.as_str()),
                                        input_tokens: meta.input_tokens,
                                        output_tokens: meta.output_tokens,
                                        estimated_cost_usd: meta.estimated_cost_usd,
                                        summary: meta.summary.as_deref(),
                                    };
                                    if let Err(e) =
                                        self.store.save_turn_checkpoint(&cp_record).await
                                    {
                                        warn!(
                                            job_id = %job_id,
                                            turn = meta.turn,
                                            error = %e,
                                            "failed to persist turn snapshot checkpoint"
                                        );
                                    } else {
                                        let _ = self.store.prune_turn_checkpoints(job_id, 50).await;
                                    }
                                }
                            }
                        }
                        Some(NativeRuntimeUpdate::AuditCommand(cap)) => {
                            let event_seq = tool_seq_by_call_id.get(&cap.tool_call_id).copied();
                            if let Err(e) = self
                                .audit
                                .record_command(NewCommandRun {
                                    job_id,
                                    job_title: job.title.clone(),
                                    repo_path: job.repo_path.clone(),
                                    agent: job.agent,
                                    event_seq,
                                    turn: Some(cap.turn),
                                    tool_call_id: Some(cap.tool_call_id),
                                    tool_name: cap.tool_name,
                                    command: cap.command,
                                    working_dir: Some(cap.working_dir),
                                    started_at: cap.started_at,
                                    finished_at: Some(cap.finished_at),
                                    duration_ms: Some(cap.duration_ms),
                                    exit_code: cap.exit_code,
                                    output_excerpt: cap.output_excerpt,
                                    approval_outcome: cap.approval_outcome,
                                    policy_action: cap.policy_action,
                                    policy_rule: cap.policy_rule,
                                    actor_id: job.created_by,
                                    actor_name: job.created_by_name.clone(),
                                })
                                .await
                            {
                                warn!(job_id = %job_id, error = %e, "failed to persist native command audit");
                            }
                        }
                        Some(NativeRuntimeUpdate::AuditFileChange(cap)) => {
                            let event_seq = tool_seq_by_call_id.get(&cap.tool_call_id).copied();
                            recorded_files.insert((cap.path.clone(), cap.after_sha256.clone()));
                            if let Err(e) = self
                                .audit
                                .record_file_change(NewFileChange {
                                    job_id,
                                    job_title: job.title.clone(),
                                    repo_path: job.repo_path.clone(),
                                    agent: job.agent,
                                    event_seq,
                                    turn: Some(cap.turn),
                                    tool_call_id: Some(cap.tool_call_id),
                                    source: cap.source,
                                    change_kind: cap.change_kind,
                                    path: cap.path,
                                    old_path: None,
                                    before_sha256: cap.before_sha256,
                                    after_sha256: cap.after_sha256,
                                    added_lines: cap.added_lines,
                                    removed_lines: cap.removed_lines,
                                    diff_patch: cap.diff_patch,
                                    approval_outcome: cap.approval_outcome,
                                    policy_action: cap.policy_action,
                                    policy_rule: cap.policy_rule,
                                    actor_id: job.created_by,
                                    actor_name: job.created_by_name.clone(),
                                    created_at: cap.created_at,
                                })
                                .await
                            {
                                warn!(job_id = %job_id, error = %e, "failed to persist native file change audit");
                            }
                        }
                        None => updates_open = false,
                    }
                }
                req = approval_rx.recv(), if approvals_open => {
                    match req {
                        Some(approval) => {
                            self.handle_approval_request(job_id, approval).await;
                        }
                        None => approvals_open = false,
                    }
                }
            }
        }

        let res = native_task.await;
        if self.runner_name != "k8s-pod" {
            reconcile_workspace_git_changes(&self.audit, job, &handle.path, &policy, &recorded_files)
                .await;
        } else if let Some(ref pvc_root) = self.k8s_pvc_mount_path {
            let ws_dir = pvc_root.join(workspace_subpath_for_job(job_id));
            if ws_dir.exists() {
                reconcile_workspace_git_changes(&self.audit, job, &ws_dir, &policy, &recorded_files)
                    .await;
            }
        }
        self.finalize_structured_run(job_id, res).await;
    }

    async fn finalize_structured_run(
        &self,
        job_id: Uuid,
        join_res: std::result::Result<Result<()>, tokio::task::JoinError>,
    ) {
        let was_cancelled = self.is_cancelled(job_id).await;
        let prior = self.current_status(job_id).await.or(Some(JobStatus::Running));
        match join_res {
            Ok(Ok(())) => {
                if was_cancelled {
                    let _ = self
                        .transition_status(
                            job_id,
                            prior,
                            JobStatus::Cancelled,
                            Some("Job cancelled by user".to_string()),
                            None,
                            None,
                        )
                        .await;
                } else {
                    let _ = self
                        .transition_status(
                            job_id,
                            prior,
                            JobStatus::Succeeded,
                            Some("Agent completed successfully".to_string()),
                            Some(0),
                            None,
                        )
                        .await;
                }
            }
            Ok(Err(e)) => {
                if was_cancelled {
                    let _ = self
                        .transition_status(
                            job_id,
                            prior,
                            JobStatus::Cancelled,
                            Some("Job cancelled by user".to_string()),
                            None,
                            None,
                        )
                        .await;
                } else {
                    self.metrics.inc_runner_error();
                    let msg = e.to_string();
                    let _ = self
                        .emit_event(
                            job_id,
                            EventPayload::SystemNotice {
                                level: NoticeLevel::Error,
                                message: msg.clone(),
                            },
                        )
                        .await;
                    let _ = self
                        .transition_status(
                            job_id,
                            prior,
                            JobStatus::Failed,
                            Some(msg.clone()),
                            Some(1),
                            Some(&msg),
                        )
                        .await;
                }
            }
            Err(e) => {
                self.metrics.inc_runner_error();
                let msg = format!("Agent task panicked: {e}");
                let _ = self
                    .transition_status(
                        job_id,
                        prior,
                        JobStatus::Failed,
                        Some(msg.clone()),
                        Some(1),
                        Some(&msg),
                    )
                    .await;
            }
        }
    }

    async fn execute_cli_job(
        &self,
        job: &Job,
        handle: &WorkspaceHandle,
        job_extra_env: &HashMap<String, String>,
        plugin: Option<ResolvedRuntimePlugin>,
        allow_repo_local: bool,
    ) {
        let job_id = job.id;
        let is_remote_node = self.is_remote_node_job(job_id).await;
        let resolve_locally = !self.is_containerized_runner() && !is_remote_node;
        let runtime_cfg = if plugin.is_none() {
            self.settings.resolve_runtime_config(job.agent).await
        } else {
            None
        };
        let mut effective_job = job.clone();
        if let Some(ref cfg) = runtime_cfg {
            if effective_job.command_override.is_none() && cfg.binary_path.is_some() {
                effective_job.command_override = cfg.binary_path.clone();
            }
            if effective_job.model.is_none() && cfg.default_model.is_some() {
                effective_job.model = cfg.default_model.clone();
            }
        }
        let spec_result = if let Some(ref p) = plugin {
            burl_agent::plugin::build_plugin_launch_spec(
                &p.def,
                &effective_job,
                handle.path.clone(),
                resolve_locally,
            )
        } else {
            burl_agent::build_launch_spec_with_resolution(
                &effective_job,
                handle.path.clone(),
                resolve_locally,
            )
        };
        let mut launch_spec = match spec_result {
            Ok(spec) => spec,
            Err(e) => {
                self.fail_job_with_notice(
                    job_id,
                    Some(JobStatus::Provisioning),
                    "Agent launch configuration failed",
                    &e.to_string(),
                )
                .await;
                return;
            }
        };

        let auth_env = self
            .provider_auth
            .prepare_job_auth(
                job.agent,
                job.runtime_plugin_id.as_deref(),
                job.created_by,
                self.is_containerized_runner(),
            )
            .await;
        let auth_subpath = auth_env.auth_subpath.clone();
        for (k, v) in auth_env.env_vars {
            if !burl_core::is_blocked_child_env(&k) {
                launch_spec.env.insert(k, v);
            }
        }

        if let Some(ref p) = plugin {
            for (k, v) in &p.secret_env_vars {
                if !burl_core::is_blocked_child_env(k) {
                    launch_spec.env.insert(k.clone(), v.clone());
                }
            }
            if let Some(img) = p
                .def
                .k8s_image
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                launch_spec
                    .env
                    .entry("BURL_K8S_STEP_IMAGE".to_string())
                    .or_insert_with(|| img.to_string());
            }
        }

        if let Some(ref cfg) = runtime_cfg {
            if !cfg.extra_args.is_empty() && job.agent != AgentKind::CustomShell {
                launch_spec.args.extend(cfg.extra_args.iter().cloned());
            }
            for (k, v) in &cfg.env_vars {
                if !burl_core::is_blocked_child_env(k) {
                    launch_spec.env.insert(k.clone(), v.clone());
                }
            }
        }
        for (k, v) in job_extra_env {
            if !burl_core::is_blocked_child_env(k) {
                launch_spec.env.insert(k.clone(), v.clone());
            }
        }
        self.inject_user_home_env(job.created_by, &mut launch_spec.env);
        self.inject_container_exec_env(job_id, &mut launch_spec.env)
            .await;
        self.inject_job_spawn_env(job, &mut launch_spec.env).await;
        self.inject_slurm_tools_env(job_id, &mut launch_spec.env)
            .await;

        let mut custom_shell_audit: Option<CustomShellAuditCtx> = None;
        if job.agent == AgentKind::CustomShell {
            let cmd_str = effective_job
                .command_override
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(effective_job.prompt.as_str())
                .trim()
                .to_string();
            let policy = self.settings.policy_engine().await;
            let decision = policy.evaluate_command(&cmd_str);
            let mut approval_outcome = ApprovalOutcome::Auto;

            if decision.action == PolicyAction::Deny {
                let rule_label = decision
                    .rule_name
                    .as_deref()
                    .unwrap_or("command policy");
                let reason_msg = format!("Blocked by policy '{rule_label}': {}", decision.reason);
                let notice_seq = self
                    .emit_event(
                        job_id,
                        EventPayload::SystemNotice {
                            level: NoticeLevel::Warn,
                            message: reason_msg.clone(),
                        },
                    )
                    .await
                    .ok()
                    .map(|e| e.seq as i64);
                let now = Utc::now();
                let _ = self
                    .audit
                    .record_command(NewCommandRun {
                        job_id,
                        job_title: job.title.clone(),
                        repo_path: job.repo_path.clone(),
                        agent: job.agent,
                        event_seq: notice_seq,
                        turn: Some(1),
                        tool_call_id: None,
                        tool_name: "custom_shell".to_string(),
                        command: cmd_str,
                        working_dir: Some(handle.path.display().to_string()),
                        started_at: now,
                        finished_at: Some(now),
                        duration_ms: Some(0),
                        exit_code: Some(126),
                        output_excerpt: Some(reason_msg.clone()),
                        approval_outcome: ApprovalOutcome::PolicyDenied,
                        policy_action: Some(PolicyAction::Deny),
                        policy_rule: decision.rule_name,
                        actor_id: job.created_by,
                        actor_name: job.created_by_name.clone(),
                    })
                    .await;
                let _ = self
                    .transition_status(
                        job_id,
                        Some(JobStatus::Provisioning),
                        JobStatus::Failed,
                        Some(reason_msg.clone()),
                        Some(126),
                        Some(&reason_msg),
                    )
                    .await;
                return;
            } else if decision.action == PolicyAction::RequireApproval || job.require_approval {
                let (control, _rx, _pol) = self.register_control(job_id, true).await;
                let _ = self
                    .transition_status(
                        job_id,
                        Some(JobStatus::Provisioning),
                        JobStatus::Running,
                        Some("Evaluating command policy approval".to_string()),
                        None,
                        None,
                    )
                    .await;
                let req_id = format!("policy-shell-{}", Uuid::new_v4().simple());
                let (reply_tx, reply_rx) = oneshot::channel();
                let title = match &decision.rule_name {
                    Some(rn) => format!("Policy [{rn}] requires approval: {cmd_str}"),
                    None => format!("Approve shell command: {cmd_str}"),
                };
                self.handle_approval_request(
                    job_id,
                    ApprovalRequest {
                        request_id: req_id,
                        tool: "custom_shell".to_string(),
                        title,
                        input: serde_json::json!({
                            "command": cmd_str,
                            "policy_rule": decision.rule_name,
                            "policy_reason": decision.reason,
                        }),
                        reply_tx,
                    },
                )
                .await;

                let approved = tokio::select! {
                    _ = control.cancel.cancelled() => {
                        let _ = self
                            .transition_status(
                                job_id,
                                Some(JobStatus::WaitingForInput),
                                JobStatus::Cancelled,
                                Some("Cancelled while waiting for policy approval".to_string()),
                                None,
                                None,
                            )
                            .await;
                        return;
                    }
                    res = reply_rx => res.map(|d| d.approved).unwrap_or(false),
                };

                if !approved {
                    let msg = "Shell command denied by human reviewer".to_string();
                    let notice_seq = self
                        .emit_event(
                            job_id,
                            EventPayload::SystemNotice {
                                level: NoticeLevel::Warn,
                                message: msg.clone(),
                            },
                        )
                        .await
                        .ok()
                        .map(|e| e.seq as i64);
                    let now = Utc::now();
                    let _ = self
                        .audit
                        .record_command(NewCommandRun {
                            job_id,
                            job_title: job.title.clone(),
                            repo_path: job.repo_path.clone(),
                            agent: job.agent,
                            event_seq: notice_seq,
                            turn: Some(1),
                            tool_call_id: None,
                            tool_name: "custom_shell".to_string(),
                            command: cmd_str,
                            working_dir: Some(handle.path.display().to_string()),
                            started_at: now,
                            finished_at: Some(now),
                            duration_ms: Some(0),
                            exit_code: Some(126),
                            output_excerpt: Some(msg.clone()),
                            approval_outcome: ApprovalOutcome::Denied,
                            policy_action: Some(decision.action),
                            policy_rule: decision.rule_name,
                            actor_id: job.created_by,
                            actor_name: job.created_by_name.clone(),
                        })
                        .await;
                    let _ = self
                        .transition_status(
                            job_id,
                            Some(JobStatus::Running),
                            JobStatus::Failed,
                            Some(msg.clone()),
                            Some(126),
                            Some(&msg),
                        )
                        .await;
                    return;
                }
                approval_outcome = ApprovalOutcome::Approved;
            }

            custom_shell_audit = Some(CustomShellAuditCtx {
                command: cmd_str,
                working_dir: handle.path.display().to_string(),
                started_at: Utc::now(),
                event_seq: None,
                approval_outcome,
                decision,
            });
        }

        let launch_seq = self
            .emit_event(
                job_id,
                EventPayload::SystemNotice {
                    level: NoticeLevel::Info,
                    message: format!(
                        "Launching `{}` in {}",
                        launch_spec.program,
                        handle.path.display()
                    ),
                },
            )
            .await
            .ok()
            .map(|e| e.seq as i64);

        if let Some(ref mut ctx) = custom_shell_audit {
            ctx.event_seq = launch_seq;
            ctx.started_at = Utc::now();
        }

        let running = match self.runner.start(handle, launch_spec).await {
            Ok(proc_handle) => proc_handle,
            Err(e) => {
                self.fail_job_with_notice(
                    job_id,
                    Some(JobStatus::Provisioning),
                    "Failed to start agent process",
                    &e.to_string(),
                )
                .await;
                return;
            }
        };

        let prior = self
            .current_status(job_id)
            .await
            .or(Some(JobStatus::Provisioning));
        if prior != Some(JobStatus::Running) {
            let _ = self
                .transition_status(
                    job_id,
                    prior,
                    JobStatus::Running,
                    Some("Agent process running".to_string()),
                    None,
                    None,
                )
                .await;
        }

        self.consume_running_process(job, running, custom_shell_audit, allow_repo_local)
            .await;

        if let Some(ref sp) = auth_subpath {
            self.provider_auth
                .sync_after_job(
                    job.agent,
                    job.runtime_plugin_id.as_deref(),
                    sp,
                    job.created_by,
                    job.created_by_name.clone(),
                )
                .await;
        }
    }

    /// Streams output chunks from a running process (freshly started or re-attached on K8s startup
    /// reconciliation), coalescing token deltas and finalizing exit status cleanly.
    async fn consume_running_process(
        &self,
        job: &Job,
        mut running: RunningProcess,
        custom_shell_audit: Option<CustomShellAuditCtx>,
        allow_repo_local: bool,
    ) {
        let job_id = job.id;
        let policy = self.settings.policy_engine().await;
        let ws_display = job
            .workspace_path
            .clone()
            .unwrap_or_else(|| job.repo_path.clone());
        let plugin_def = if job.agent == AgentKind::Plugin {
            if let Some(pid) = job.runtime_plugin_id.as_deref() {
                self.settings
                    .resolve_runtime_plugin(pid, Some(Path::new(&ws_display)), allow_repo_local)
                    .await
                    .map(|p| p.def)
            } else {
                None
            }
        } else {
            None
        };
        let mut tracker = CliEventAuditTracker::new(job.clone(), ws_display, Arc::clone(&policy));
        let mut shell_output_excerpt = String::new();
        let mut delta_buf = DeltaCoalescer::default();
        let mut flush_tick = tokio::time::interval(Duration::from_millis(60));
        flush_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        loop {
            tokio::select! {
                chunk_opt = running.output_rx.recv() => {
                    let Some(chunk) = chunk_opt else {
                        break;
                    };
                    if custom_shell_audit.is_some() && shell_output_excerpt.len() < 4096 {
                        if !shell_output_excerpt.is_empty() {
                            shell_output_excerpt.push('\n');
                        }
                        shell_output_excerpt.push_str(&chunk.line);
                    }
                    let events = match plugin_def.as_ref() {
                        Some(p) => burl_agent::plugin::parse_plugin_output_line(p, chunk.stream, &chunk.line),
                        None => burl_agent::parse_output_line(job.agent, chunk.stream, &chunk.line),
                    };
                    for payload in events {
                        match payload {
                            EventPayload::AgentMessageDelta { message_id, role, delta } => {
                                if let Some(flushed) = delta_buf.push(message_id, role, delta) {
                                    if let Err(e) = self.emit_event(job_id, flushed).await {
                                        warn!(job_id = %job_id, error = %e, "failed to persist coalesced delta");
                                    }
                                }
                            }
                            other => {
                                if let Some(flushed) = delta_buf.flush() {
                                    if let Err(e) = self.emit_event(job_id, flushed).await {
                                        warn!(job_id = %job_id, error = %e, "failed to persist coalesced delta");
                                    }
                                }
                                match self.emit_event(job_id, other).await {
                                    Ok(saved) => {
                                        if let Some(entry) = tracker.observe(saved.seq, &saved.payload) {
                                            self.persist_audit_entry(job_id, entry).await;
                                        }
                                    }
                                    Err(e) => {
                                        warn!(job_id = %job_id, error = %e, "failed to persist job event");
                                    }
                                }
                            }
                        }
                    }
                }
                _ = flush_tick.tick(), if !delta_buf.is_empty() => {
                    if let Some(flushed) = delta_buf.flush() {
                        if let Err(e) = self.emit_event(job_id, flushed).await {
                            warn!(job_id = %job_id, error = %e, "failed to persist coalesced delta");
                        }
                    }
                }
            }
        }
        if let Some(flushed) = delta_buf.flush() {
            if let Err(e) = self.emit_event(job_id, flushed).await {
                warn!(job_id = %job_id, error = %e, "failed to persist final coalesced delta");
            }
        }

        let exit_res = running.exit_rx.await;
        let finished_at = Utc::now();

        if let Some(ctx) = custom_shell_audit {
            let exit_code = match &exit_res {
                Ok(Ok(code)) => *code,
                _ => None,
            };
            let duration_ms = (finished_at - ctx.started_at).num_milliseconds().max(0);
            let excerpt = (!shell_output_excerpt.is_empty()).then_some(shell_output_excerpt);
            if let Err(e) = self
                .audit
                .record_command(NewCommandRun {
                    job_id,
                    job_title: job.title.clone(),
                    repo_path: job.repo_path.clone(),
                    agent: job.agent,
                    event_seq: ctx.event_seq,
                    turn: Some(1),
                    tool_call_id: None,
                    tool_name: "custom_shell".to_string(),
                    command: ctx.command,
                    working_dir: Some(ctx.working_dir),
                    started_at: ctx.started_at,
                    finished_at: Some(finished_at),
                    duration_ms: Some(duration_ms),
                    exit_code,
                    output_excerpt: excerpt,
                    approval_outcome: ctx.approval_outcome,
                    policy_action: Some(ctx.decision.action),
                    policy_rule: ctx.decision.rule_name,
                    actor_id: job.created_by,
                    actor_name: job.created_by_name.clone(),
                })
                .await
            {
                warn!(job_id = %job_id, error = %e, "failed to record custom-shell command audit");
            }
        }

        if let Ok(target) = self.resolve_job_workspace_target(job_id).await {
            match target {
                WorkspaceTarget::Local(ws_dir) => {
                    reconcile_workspace_git_changes(
                        &self.audit,
                        job,
                        &ws_dir,
                        &policy,
                        &HashSet::new(),
                    )
                    .await;
                }
                WorkspaceTarget::RemoteExec(_) => {
                    reconcile_remote_git_changes(
                        &self.audit,
                        self.runner.as_ref(),
                        job,
                        &policy,
                        &HashSet::new(),
                    )
                    .await;
                }
            }
        }

        let was_cancelled = self.is_cancelled(job_id).await;
        let prior = self.current_status(job_id).await.or(Some(JobStatus::Running));

        match exit_res {
            Ok(Ok(code)) => {
                if was_cancelled {
                    let _ = self
                        .transition_status(
                            job_id,
                            prior,
                            JobStatus::Cancelled,
                            Some("Job cancelled by user".to_string()),
                            code,
                            None,
                        )
                        .await;
                } else if code == Some(0) {
                    let _ = self
                        .transition_status(
                            job_id,
                            prior,
                            JobStatus::Succeeded,
                            Some("Completed with exit code 0".to_string()),
                            code,
                            None,
                        )
                        .await;
                } else {
                    let msg = match code {
                        Some(c) => format!("Process exited with non-zero code {c}"),
                        None => "Process terminated by signal".to_string(),
                    };
                    let _ = self
                        .transition_status(
                            job_id,
                            prior,
                            JobStatus::Failed,
                            Some(msg.clone()),
                            code,
                            Some(&msg),
                        )
                        .await;
                }
            }
            Ok(Err(e)) => {
                self.metrics.inc_runner_error();
                let msg = format!("Process wait failed: {e}");
                let _ = self
                    .transition_status(
                        job_id,
                        prior,
                        JobStatus::Failed,
                        Some(msg.clone()),
                        None,
                        Some(&msg),
                    )
                    .await;
            }
            Err(_) => {
                self.metrics.inc_runner_error();
                let msg = "Process monitor channel closed unexpectedly".to_string();
                let _ = self
                    .transition_status(
                        job_id,
                        prior,
                        JobStatus::Failed,
                        Some(msg.clone()),
                        None,
                        Some(&msg),
                    )
                    .await;
            }
        }
    }

    async fn is_cancelled(&self, job_id: Uuid) -> bool {
        self.cancelled_jobs.read().await.contains(&job_id)
    }

    pub async fn cancel_job(&self, job_id: Uuid) -> Result<Job> {
        let job = self
            .store
            .get_job(job_id)
            .await?
            .ok_or(BurlError::JobNotFound(job_id))?;

        if job.status.is_terminal() {
            return Ok(job);
        }

        self.cancelled_jobs.write().await.insert(job_id);
        let _ = self
            .emit_event(
                job_id,
                EventPayload::SystemNotice {
                    level: NoticeLevel::Warn,
                    message: "Cancellation requested…".to_string(),
                },
            )
            .await;

        self.scheduler.cancel_queued(job_id);
        self.slurm_cluster.cancel_all_for_burl_job(job_id).await;
        if let Some(tok) = self.queued_cancels.read().await.get(&job_id) {
            tok.cancel();
        }
        if let Some(ctrl) = self.active_controls.read().await.get(&job_id) {
            ctrl.cancel.cancel();
        }
        self.runner.cancel(job_id).await?;

        if self.store.is_cluster_backed() {
            let _ = self
                .store
                .publish_control_command(&ControlCommand::Cancel { job_id })
                .await;
        }

        self.store
            .get_job(job_id)
            .await?
            .ok_or(BurlError::JobNotFound(job_id))
    }

    pub async fn retry_job(
        self: &Arc<Self>,
        job_id: Uuid,
        actor: &ActorContext,
    ) -> Result<Job> {
        let existing = self
            .store
            .get_job(job_id)
            .await?
            .ok_or(BurlError::JobNotFound(job_id))?;

        let req = CreateJobRequest {
            title: Some(existing.title),
            prompt: existing.prompt,
            agent: existing.agent,
            runtime_plugin_id: existing.runtime_plugin_id,
            repo_path: Some(existing.repo_path),
            base_branch: existing.base_branch,
            command_override: existing.command_override,
            model: existing.model,
            require_approval: existing.require_approval,
            max_turns: existing.max_turns,
            max_cost_usd: existing.max_cost_usd,
            thinking_token_budget: existing.thinking_token_budget,
            orchestrator_model: existing.orchestrator_model,
            orchestrator_thinking_token_budget: existing.orchestrator_thinking_token_budget,
            system_prompt: existing.system_prompt,
            system_prompt_replace: existing.system_prompt_replace,
            visibility: Some(existing.visibility),
            project_id: existing.project_id,
            task_id: existing.task_id,
            runner_tags: existing.runner_tags,
            queue: existing.queue,
            auto_spawn_jobs: Some(existing.auto_spawn_jobs),
            auto_spawn_max_depth: existing.auto_spawn_max_depth,
            auto_spawn_max_children: existing.auto_spawn_max_children,
        };

        self.create_and_start_job(req, actor).await
    }

    pub async fn mark_job_applied_to_project(
        &self,
        job_id: Uuid,
        commit_sha: Option<&str>,
    ) -> Result<Option<Job>> {
        let updated = self
            .store
            .mark_job_applied_to_project(job_id, Utc::now(), commit_sha)
            .await?;
        if let Some(ref job) = updated {
            let _ = self
                .dashboard_tx
                .send(DashboardEvent::JobUpdated { job: job.clone() });
        }
        Ok(updated)
    }

    pub async fn delete_job(&self, job_id: Uuid) -> Result<()> {
        let job = self
            .store
            .get_job(job_id)
            .await?
            .ok_or(BurlError::JobNotFound(job_id))?;

        if job.status.is_active() {
            return Err(BurlError::InvalidState(
                "cannot delete an active job; cancel it first".to_string(),
            ));
        }

        self.pty.close(job_id).await;

        let handle = match self.workspaces.write().await.remove(&job_id) {
            Some(h) => Some(h),
            None => {
                // Reconstruct workspace handle from persisted DB metadata so post-restart deletes
                // still remove git worktrees/branches and Kubernetes pods cleanly.
                let ws_path = job
                    .workspace_path
                    .as_deref()
                    .filter(|p| !p.trim().is_empty())
                    .map(PathBuf::from);
                ws_path.map(|path| WorkspaceHandle {
                    job_id,
                    path,
                    repo_root: Some(PathBuf::from(&job.repo_path)),
                    base_branch: job.base_branch.clone(),
                    branch: job.worktree_branch.clone(),
                    is_worktree: self.runner_name != "k8s-pod" && job.worktree_branch.is_some(),
                    note: None,
                })
            }
        };

        if let Some(h) = handle {
            let _ = self.runner.cleanup(&h).await;
        }

        // In k8s-pod mode with a mounted shared PVC, clean up the per-job subPath directory.
        if self.runner_name == "k8s-pod" {
            if let Some(pvc_mount) = &self.k8s_pvc_mount_path {
                let job_dir = pvc_mount.join(workspace_subpath_for_job(job_id));
                if job_dir.is_dir() {
                    let _ = tokio::fs::remove_dir_all(&job_dir).await;
                }
            }
        }

        self.job_channels.write().await.remove(&job_id);
        self.queued_cancels.write().await.remove(&job_id);
        self.store.delete_job(job_id).await?;
        let _ = self
            .dashboard_tx
            .send(DashboardEvent::JobDeleted { job_id });
        Ok(())
    }
}

fn derive_title(prompt: &str) -> String {
    let first_line = prompt
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("Untitled Job");

    const MAX_CHARS: usize = 64;
    if first_line.chars().count() <= MAX_CHARS {
        first_line.to_string()
    } else {
        let truncated: String = first_line.chars().take(MAX_CHARS - 1).collect();
        format!("{truncated}…")
    }
}

/// Coalesces rapid token-by-token `AgentMessageDelta` events into smooth chunks before
/// persisting to SQLite/Postgres and broadcasting over WebSockets.
#[derive(Default)]
struct DeltaCoalescer {
    message_id: Option<String>,
    role: Option<String>,
    buf: String,
}

impl DeltaCoalescer {
    const MAX_BUFFERED_BYTES: usize = 512;

    fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    fn push(
        &mut self,
        message_id: Option<String>,
        role: String,
        delta: String,
    ) -> Option<EventPayload> {
        if delta.is_empty() {
            return None;
        }

        let key_changed = !self.buf.is_empty()
            && (self.message_id != message_id || self.role.as_deref() != Some(role.as_str()));

        let flushed = if key_changed { self.flush() } else { None };

        if self.buf.is_empty() {
            self.message_id = message_id;
            self.role = Some(role);
        }
        self.buf.push_str(&delta);

        if flushed.is_some() {
            return flushed;
        }
        if self.buf.len() >= Self::MAX_BUFFERED_BYTES {
            return self.flush();
        }
        None
    }

    fn flush(&mut self) -> Option<EventPayload> {
        if self.buf.is_empty() {
            return None;
        }
        let delta = std::mem::take(&mut self.buf);
        let message_id = self.message_id.take();
        let role = self.role.take().unwrap_or_else(|| "assistant".to_string());
        Some(EventPayload::AgentMessageDelta {
            message_id,
            role,
            delta,
        })
    }
}

struct ParsedTurnCheckpointMeta {
    turn: u32,
    input_tokens: u64,
    output_tokens: u64,
    estimated_cost_usd: Option<f64>,
    summary: Option<String>,
}

fn parse_turn_checkpoint_metadata(cp_json: &str) -> Option<ParsedTurnCheckpointMeta> {
    let val = serde_json::from_str::<serde_json::Value>(cp_json).ok()?;
    let turn = val.get("turn").and_then(|v| v.as_u64())? as u32;
    let input_tokens = val
        .get("total_input_tokens")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let output_tokens = val
        .get("total_output_tokens")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let estimated_cost_usd = val.get("estimated_cost_usd").and_then(|v| v.as_f64());

    let summary = val
        .get("messages")
        .and_then(|v| v.as_array())
        .and_then(|msgs| {
            msgs.iter().rev().find_map(|m| {
                if m.get("role").and_then(|r| r.as_str()) != Some("assistant") {
                    return None;
                }
                if let Some(text) = m.get("text").and_then(|t| t.as_str()) {
                    if let Some(first_line) = text
                        .lines()
                        .map(str::trim)
                        .find(|l| !l.is_empty())
                    {
                        let clipped: String = first_line.chars().take(160).collect();
                        return Some(clipped);
                    }
                }
                if let Some(tools) = m.get("tool_calls").and_then(|t| t.as_array()) {
                    let names: Vec<&str> = tools
                        .iter()
                        .filter_map(|tc| tc.get("name").and_then(|n| n.as_str()))
                        .take(4)
                        .collect();
                    if !names.is_empty() {
                        return Some(format!("Tools: {}", names.join(", ")));
                    }
                }
                None
            })
        });

    Some(ParsedTurnCheckpointMeta {
        turn,
        input_tokens,
        output_tokens,
        estimated_cost_usd,
        summary,
    })
}

fn derive_variant_label(spec: &ComparisonVariantSpec, idx: usize) -> String {
    if let Some(label) = spec
        .label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return label.chars().take(48).collect();
    }
    if let Some(model) = spec
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return model.chars().take(48).collect();
    }
    if let Some(pid) = spec
        .runtime_plugin_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return pid.chars().take(48).collect();
    }
    format!("{} #{}", spec.agent.as_str(), idx + 1)
}

fn extract_variant_label(job: &Job) -> String {
    if let Some(rest) = job.title.strip_prefix("[Arena · ") {
        if let Some((label, _)) = rest.split_once(']') {
            let trimmed = label.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    if let Some(model) = job.model.as_deref().filter(|s| !s.trim().is_empty()) {
        return model.to_string();
    }
    if let Some(pid) = job
        .runtime_plugin_id
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        return pid.to_string();
    }
    job.agent.as_str().to_string()
}

fn parse_git_numstat_and_porcelain(
    numstat: &str,
    porcelain: &str,
) -> (Vec<String>, usize, usize) {
    let mut files = Vec::new();
    let mut seen = HashSet::new();
    let mut added: usize = 0;
    let mut removed: usize = 0;

    for line in numstat.lines() {
        let mut parts = line.splitn(3, '\t');
        let Some(a) = parts.next() else { continue };
        let Some(r) = parts.next() else { continue };
        let Some(p) = parts.next() else { continue };
        if let Ok(n) = a.trim().parse::<usize>() {
            added += n;
        }
        if let Ok(n) = r.trim().parse::<usize>() {
            removed += n;
        }
        let path = p.trim();
        if !path.is_empty() && seen.insert(path.to_string()) {
            files.push(path.to_string());
        }
    }

    for line in porcelain.lines() {
        if line.len() < 4 {
            continue;
        }
        let raw_path = line[3..].trim();
        let path = raw_path
            .rsplit_once(" -> ")
            .map(|(_, dst)| dst.trim())
            .unwrap_or(raw_path)
            .trim_matches('"');
        if !path.is_empty() && seen.insert(path.to_string()) {
            files.push(path.to_string());
        }
    }

    (files, added, removed)
}

async fn collect_local_git_diff_stats(ws_dir: &Path) -> Option<(Vec<String>, usize, usize)> {
    let mut status_cmd = tokio::process::Command::new("git");
    burl_core::scrub_std_command_env(status_cmd.as_std_mut());
    let status_out = status_cmd
        .arg("-C")
        .arg(ws_dir)
        .args(["status", "--porcelain"])
        .output()
        .await
        .ok()?;
    if !status_out.status.success() {
        return None;
    }
    let porcelain = String::from_utf8_lossy(&status_out.stdout).into_owned();

    let mut head_cmd = tokio::process::Command::new("git");
    burl_core::scrub_std_command_env(head_cmd.as_std_mut());
    let numstat_head = head_cmd
        .arg("-C")
        .arg(ws_dir)
        .args(["diff", "--numstat", "HEAD"])
        .output()
        .await
        .ok();
    let numstat = match numstat_head {
        Some(out) if out.status.success() => String::from_utf8_lossy(&out.stdout).into_owned(),
        _ => {
            let mut fb_cmd = tokio::process::Command::new("git");
            burl_core::scrub_std_command_env(fb_cmd.as_std_mut());
            let fallback = fb_cmd
                .arg("-C")
                .arg(ws_dir)
                .args(["diff", "--numstat"])
                .output()
                .await
                .ok()?;
            String::from_utf8_lossy(&fallback.stdout).into_owned()
        }
    };

    Some(parse_git_numstat_and_porcelain(&numstat, &porcelain))
}

fn local_git_branch_exists(repo_dir: &Path, branch: &str) -> bool {
    if !repo_dir.is_dir() || branch.trim().is_empty() {
        return false;
    }
    let mut cmd = std::process::Command::new("git");
    burl_core::scrub_std_command_env(&mut cmd);
    cmd.arg("-C")
        .arg(repo_dir)
        .args([
            "show-ref",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}"),
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Fetches `HEAD` from `source_ws` into `refs/heads/<target_branch>` inside `repo_dir`.
/// When `allow_force` is `false`, performs a fast-forward-only update (returning `Ok(false)`
/// cleanly if `target_branch` diverged, without clobbering commits from parallel children).
async fn sync_branch_ref_into_local_repo(
    repo_dir: &Path,
    source_ws: &Path,
    target_branch: &str,
    allow_force: bool,
) -> Result<bool> {
    burl_core::validate_git_ref_name(target_branch)?;
    let same_dir = std::fs::canonicalize(repo_dir)
        .ok()
        .zip(std::fs::canonicalize(source_ws).ok())
        .is_some_and(|(a, b)| a == b);
    if same_dir {
        return Ok(true);
    }

    let refspec = if allow_force {
        format!("+HEAD:refs/heads/{target_branch}")
    } else {
        format!("HEAD:refs/heads/{target_branch}")
    };

    let mut cmd = tokio::process::Command::new("git");
    burl_core::scrub_std_command_env(cmd.as_std_mut());
    let out = cmd
        .arg("-C")
        .arg(repo_dir)
        .args(["fetch", "--no-tags", "--"])
        .arg(source_ws)
        .arg(&refspec)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .output()
        .await
        .map_err(|e| BurlError::Runner(format!("git fetch autonomous branch failed: {e}")))?;

    if out.status.success() {
        return Ok(true);
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    if !allow_force
        && (stderr.contains("non-fast-forward") || stderr.contains("[rejected]"))
    {
        return Ok(false);
    }
    Err(BurlError::Runner(format!(
        "git fetch into '{target_branch}' failed: {}",
        stderr.trim()
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coalesces_same_message_deltas_and_flushes_on_key_change() {
        let mut c = DeltaCoalescer::default();
        assert!(c.is_empty());
        assert!(c
            .push(Some("step-1".into()), "assistant".into(), "Hello ".into())
            .is_none());
        assert!(c
            .push(Some("step-1".into()), "assistant".into(), "world!".into())
            .is_none());

        // Switching message_id flushes the accumulated buffer first
        let flushed = c
            .push(Some("step-2".into()), "assistant".into(), "Next".into())
            .expect("should flush previous message deltas");
        assert!(matches!(
            flushed,
            EventPayload::AgentMessageDelta { message_id, role, delta }
                if message_id.as_deref() == Some("step-1")
                && role == "assistant"
                && delta == "Hello world!"
        ));

        let final_flush = c.flush().expect("should flush remaining delta");
        assert!(matches!(
            final_flush,
            EventPayload::AgentMessageDelta { message_id, delta, .. }
                if message_id.as_deref() == Some("step-2") && delta == "Next"
        ));
        assert!(c.is_empty());
    }

    #[test]
    fn parses_turn_checkpoint_metadata_with_text_and_tool_fallback() {
        let with_text = serde_json::json!({
            "turn": 3,
            "total_input_tokens": 1200,
            "total_output_tokens": 450,
            "estimated_cost_usd": 0.0125,
            "messages": [
                { "role": "user", "text": "Fix the tests" },
                { "role": "assistant", "text": "\nRefactored auth middleware\nMore details..." }
            ]
        })
        .to_string();
        let meta = parse_turn_checkpoint_metadata(&with_text).expect("meta");
        assert_eq!(meta.turn, 3);
        assert_eq!(meta.input_tokens, 1200);
        assert_eq!(meta.output_tokens, 450);
        assert_eq!(meta.estimated_cost_usd, Some(0.0125));
        assert_eq!(meta.summary.as_deref(), Some("Refactored auth middleware"));

        let with_tools = serde_json::json!({
            "turn": 4,
            "total_input_tokens": 2000,
            "total_output_tokens": 600,
            "messages": [
                {
                    "role": "assistant",
                    "text": null,
                    "tool_calls": [
                        { "id": "1", "name": "read_file", "input": {} },
                        { "id": "2", "name": "edit_file", "input": {} }
                    ]
                }
            ]
        })
        .to_string();
        let meta2 = parse_turn_checkpoint_metadata(&with_tools).expect("meta2");
        assert_eq!(meta2.turn, 4);
        assert_eq!(meta2.summary.as_deref(), Some("Tools: read_file, edit_file"));
    }

    #[test]
    fn arena_variant_labels_and_git_numstat_parse_cleanly() {
        let spec_custom = ComparisonVariantSpec {
            label: Some("Sonnet Fast".into()),
            agent: AgentKind::Native,
            runtime_plugin_id: None,
            model: Some("claude-sonnet-4".into()),
            command_override: None,
        };
        assert_eq!(derive_variant_label(&spec_custom, 0), "Sonnet Fast");

        let spec_model = ComparisonVariantSpec {
            label: None,
            agent: AgentKind::Native,
            runtime_plugin_id: None,
            model: Some("gpt-5".into()),
            command_override: None,
        };
        assert_eq!(derive_variant_label(&spec_model, 1), "gpt-5");

        let (files, added, removed) = parse_git_numstat_and_porcelain(
            "12\t3\tsrc/main.rs\n-\t-\tassets/logo.png\n",
            " M src/main.rs\n?? src/new_file.rs\nR  old.rs -> src/renamed.rs\n",
        );
        assert_eq!(added, 12);
        assert_eq!(removed, 3);
        assert_eq!(
            files,
            vec!["src/main.rs", "assets/logo.png", "src/new_file.rs", "src/renamed.rs"]
        );
    }

    #[tokio::test]
    async fn sync_branch_ref_accumulates_fast_forward_and_protects_diverged_branches() {
        let dir = std::env::temp_dir().join(format!("burl-autocommit-{}", Uuid::new_v4()));
        let base_repo = dir.join("base");
        let clone_a = dir.join("clone-a");
        let clone_b = dir.join("clone-b");
        std::fs::create_dir_all(&base_repo).unwrap();

        let run_git = |cwd: &Path, args: &[&str]| {
            let st = std::process::Command::new("git")
                .arg("-C")
                .arg(cwd)
                .args(["-c", "user.name=Test", "-c", "user.email=t@burl.local"])
                .args(args)
                .status()
                .unwrap();
            assert!(st.success(), "git {:?} failed", args);
        };

        run_git(&base_repo, &["init", "-b", "main"]);
        std::fs::write(base_repo.join("README.md"), "init\n").unwrap();
        run_git(&base_repo, &["add", "-A"]);
        run_git(&base_repo, &["commit", "-m", "initial"]);

        // Clone A commits task 1 -> creates shared autonomous branch `burl/auto-11111111`
        let st = std::process::Command::new("git")
            .args(["clone", "--no-hardlinks"])
            .arg(&base_repo)
            .arg(&clone_a)
            .status()
            .unwrap();
        assert!(st.success());
        std::fs::write(clone_a.join("task1.txt"), "one\n").unwrap();
        run_git(&clone_a, &["add", "-A"]);
        run_git(&clone_a, &["commit", "-m", "task 1"]);

        assert!(sync_branch_ref_into_local_repo(
            &base_repo,
            &clone_a,
            "burl/auto-11111111",
            false
        )
        .await
        .unwrap());
        assert!(local_git_branch_exists(&base_repo, "burl/auto-11111111"));

        // Clone A commits task 2 -> fast-forwards `burl/auto-11111111` cleanly
        std::fs::write(clone_a.join("task2.txt"), "two\n").unwrap();
        run_git(&clone_a, &["add", "-A"]);
        run_git(&clone_a, &["commit", "-m", "task 2"]);
        assert!(sync_branch_ref_into_local_repo(
            &base_repo,
            &clone_a,
            "burl/auto-11111111",
            false
        )
        .await
        .unwrap());

        // Parallel diverged clone B from `main` must NOT clobber `burl/auto-11111111` (returns Ok(false))
        let st = std::process::Command::new("git")
            .args(["clone", "--no-hardlinks", "-b", "main"])
            .arg(&base_repo)
            .arg(&clone_b)
            .status()
            .unwrap();
        assert!(st.success());
        std::fs::write(clone_b.join("parallel.txt"), "div\n").unwrap();
        run_git(&clone_b, &["add", "-A"]);
        run_git(&clone_b, &["commit", "-m", "parallel task"]);
        assert!(!sync_branch_ref_into_local_repo(
            &base_repo,
            &clone_b,
            "burl/auto-11111111",
            false
        )
        .await
        .unwrap());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
