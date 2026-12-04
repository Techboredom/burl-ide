use crate::notify::Notifier;
use crate::pty::PtyManager;
use crate::redact::SecretRedactor;
use burl_agent::control::{AgentControl, ApprovalDecision, ApprovalRequest};
use burl_agent::native::NativeRuntimeUpdate;
use burl_core::{
    validate_git_ref_name, validate_model_name, AgentKind, ApprovalDecisionRequest, BurlError,
    CreateJobRequest, DashboardEvent, EventPayload, Job, JobEvent, JobRunner, JobStatus,
    NoticeLevel, RemoteTerminal, Result, ResumeJobRequest, RunSpec, SteerJobRequest,
    WorkspaceHandle,
};
use burl_store::{DashboardNotifyKind, JobStore, StoreNotification};
use chrono::Utc;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::{broadcast, mpsc, oneshot, watch, RwLock, Semaphore};
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};
use uuid::Uuid;

const JOB_CHANNEL_CAPACITY: usize = 2048;
const DASHBOARD_CHANNEL_CAPACITY: usize = 512;

pub struct JobManagerConfig {
    pub runner_name: &'static str,
    pub default_repo_path: PathBuf,
    pub allowed_repo_roots: Vec<PathBuf>,
    pub max_concurrent_jobs: usize,
    pub default_max_turns: Option<u32>,
    pub default_max_cost_usd: Option<f64>,
}

struct ActiveControl {
    cancel: CancellationToken,
    pause_tx: watch::Sender<bool>,
    steer_tx: mpsc::Sender<String>,
}

pub struct JobManager {
    store: JobStore,
    runner: Arc<dyn JobRunner>,
    runner_name: &'static str,
    pty: Arc<PtyManager>,
    notifier: Notifier,
    redactor: Arc<SecretRedactor>,
    default_repo_path: PathBuf,
    allowed_repo_roots: Vec<PathBuf>,
    max_concurrent_jobs: usize,
    concurrency_limit: Option<Arc<Semaphore>>,
    default_max_turns: Option<u32>,
    default_max_cost_usd: Option<f64>,
    job_channels: RwLock<HashMap<Uuid, broadcast::Sender<JobEvent>>>,
    dashboard_tx: broadcast::Sender<DashboardEvent>,
    cancelled_jobs: RwLock<HashSet<Uuid>>,
    queued_cancels: RwLock<HashMap<Uuid, CancellationToken>>,
    active_controls: RwLock<HashMap<Uuid, ActiveControl>>,
    pending_approvals: RwLock<HashMap<(Uuid, String), oneshot::Sender<ApprovalDecision>>>,
    workspaces: RwLock<HashMap<Uuid, WorkspaceHandle>>,
}

fn is_remote_git_url(repo: &str) -> bool {
    let trimmed = repo.trim();
    !trimmed.starts_with('-')
        && (trimmed.starts_with("https://")
            || trimmed.starts_with("http://")
            || trimmed.starts_with("ssh://")
            || trimmed.starts_with("git@"))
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
        let concurrency_limit = (config.max_concurrent_jobs > 0)
            .then(|| Arc::new(Semaphore::new(config.max_concurrent_jobs)));

        let allowed_repo_roots = config
            .allowed_repo_roots
            .into_iter()
            .map(|p| std::fs::canonicalize(&p).unwrap_or(p))
            .collect();

        Arc::new(Self {
            store,
            runner,
            runner_name: config.runner_name,
            pty,
            notifier,
            redactor,
            default_repo_path: config.default_repo_path,
            allowed_repo_roots,
            max_concurrent_jobs: config.max_concurrent_jobs,
            concurrency_limit,
            default_max_turns: config.default_max_turns.filter(|&t| t > 0),
            default_max_cost_usd: config.default_max_cost_usd.filter(|&c| c > 0.0),
            job_channels: RwLock::new(HashMap::new()),
            dashboard_tx,
            cancelled_jobs: RwLock::new(HashSet::new()),
            queued_cancels: RwLock::new(HashMap::new()),
            active_controls: RwLock::new(HashMap::new()),
            pending_approvals: RwLock::new(HashMap::new()),
            workspaces: RwLock::new(HashMap::new()),
        })
    }

    /// Starts PostgreSQL `LISTEN/NOTIFY` cross-replica fan-out when backed by Postgres.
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
                                    let _ = mgr.dashboard_tx.send(DashboardEvent::JobCreated { job });
                                }
                            }
                            DashboardNotifyKind::JobUpdated => {
                                if let Ok(Some(job)) = mgr.store.get_job(job_id).await {
                                    let _ = mgr.dashboard_tx.send(DashboardEvent::JobUpdated { job });
                                }
                            }
                        }
                    }
                }
            }
        });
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

    pub fn runner_name(&self) -> &'static str {
        self.runner_name
    }

    pub fn notifier(&self) -> &Notifier {
        &self.notifier
    }

    pub fn default_repo_path(&self) -> &PathBuf {
        &self.default_repo_path
    }

    pub fn max_concurrent_jobs(&self) -> usize {
        self.max_concurrent_jobs
    }

    pub fn default_max_turns(&self) -> Option<u32> {
        self.default_max_turns
    }

    pub fn default_max_cost_usd(&self) -> Option<f64> {
        self.default_max_cost_usd
    }

    fn verify_allowed_repo_path(&self, candidate: &Path) -> Result<()> {
        if self.allowed_repo_roots.is_empty() {
            return Ok(());
        }
        let canonical = std::fs::canonicalize(candidate).map_err(|_| {
            BurlError::InvalidRequest(format!(
                "repository path does not exist or is inaccessible: {}",
                candidate.display()
            ))
        })?;
        if self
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

                // For non-native agents that emit UsageUpdated telemetry, enforce max_cost_usd
                // by stopping the process when the budget is exceeded. (Native agent enforces
                // its own budget cleanly with checkpoint preservation.)
                if updated.agent != AgentKind::Native {
                    if let (Some(current_cost), Some(max_cost)) = (cost, updated.max_cost_usd) {
                        if max_cost > 0.0
                            && current_cost >= max_cost
                            && !self.is_cancelled(job_id).await
                        {
                            self.cancelled_jobs.write().await.insert(job_id);
                            let _ = self
                                .persist_and_broadcast(
                                    job_id,
                                    EventPayload::SystemNotice {
                                        level: NoticeLevel::Warn,
                                        message: format!(
                                            "Cost budget reached (${current_cost:.4} >= ${max_cost:.4}) — stopping job"
                                        ),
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
        Ok(updated)
    }

    pub async fn resolve_job_workspace(&self, job_id: Uuid) -> Result<PathBuf> {
        if self.runner_name == "k8s-pod" {
            return Err(BurlError::InvalidRequest(
                "host workspace and PTY access is disabled when running in k8s-pod mode"
                    .to_string(),
            ));
        }

        let job = self
            .store
            .get_job(job_id)
            .await?
            .ok_or(BurlError::JobNotFound(job_id))?;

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

        Ok(path)
    }

    pub async fn create_and_start_job(self: &Arc<Self>, req: CreateJobRequest) -> Result<Job> {
        if req.prompt.trim().is_empty()
            && req
                .command_override
                .as_deref()
                .map(str::trim)
                .unwrap_or("")
                .is_empty()
        {
            return Err(BurlError::InvalidRequest(
                "prompt (or command_override) cannot be empty".to_string(),
            ));
        }

        if self.runner_name == "k8s-pod" && matches!(req.agent, AgentKind::Native | AgentKind::Acp)
        {
            return Err(BurlError::InvalidRequest(format!(
                "agent '{}' executes on the control-plane host and is disabled in k8s-pod mode; select a containerized CLI agent",
                req.agent
            )));
        }

        let base_branch = match req
            .base_branch
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        {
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

        let repo_path = req
            .repo_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| self.default_repo_path.display().to_string());

        if repo_path.starts_with('-') {
            return Err(BurlError::InvalidRequest(
                "repo_path cannot start with '-'".to_string(),
            ));
        }

        if !(self.runner_name == "k8s-pod" && is_remote_git_url(&repo_path)) {
            self.verify_allowed_repo_path(Path::new(&repo_path))?;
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

        let job = Job {
            id: Uuid::new_v4(),
            title,
            prompt: req.prompt,
            agent: req.agent,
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
        };

        self.store.create_job(&job).await?;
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
                    message: Some(format!("Job queued with agent '{}'", job.agent)),
                },
            )
            .await;

        let created = self.store.get_job(job.id).await?.unwrap_or(job);
        let _ = self.dashboard_tx.send(DashboardEvent::JobCreated {
            job: created.clone(),
        });

        let mgr = Arc::clone(self);
        let job_clone = created.clone();
        tokio::spawn(async move {
            mgr.execute_job(job_clone, None, None).await;
        });

        Ok(created)
    }

    pub async fn resume_job(self: &Arc<Self>, job_id: Uuid, req: ResumeJobRequest) -> Result<Job> {
        let existing = self
            .store
            .get_job(job_id)
            .await?
            .ok_or(BurlError::JobNotFound(job_id))?;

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

        self.cancelled_jobs.write().await.remove(&job_id);
        self.queued_cancels
            .write()
            .await
            .insert(job_id, CancellationToken::new());

        let updated = self
            .transition_status(
                job_id,
                Some(existing.status),
                JobStatus::Queued,
                Some("Resuming job from saved checkpoint".to_string()),
                None,
                None,
            )
            .await?;

        let mgr = Arc::clone(self);
        let job_clone = updated.clone();
        tokio::spawn(async move {
            mgr.execute_job(job_clone, Some(checkpoint), req.prompt)
                .await;
        });

        Ok(updated)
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

        let controls = self.active_controls.read().await;
        let ctrl = controls.get(&job_id).ok_or_else(|| {
            BurlError::InvalidRequest(
                "pause is supported for Native Rust and ACP agent runs".to_string(),
            )
        })?;
        let _ = ctrl.pause_tx.send(true);
        drop(controls);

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

        let controls = self.active_controls.read().await;
        if let Some(ctrl) = controls.get(&job_id) {
            let _ = ctrl.pause_tx.send(false);
        }
        drop(controls);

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

    pub async fn steer_job(&self, job_id: Uuid, req: SteerJobRequest) -> Result<Job> {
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

        let tx = {
            let controls = self.active_controls.read().await;
            controls
                .get(&job_id)
                .map(|c| c.steer_tx.clone())
                .ok_or_else(|| {
                    BurlError::InvalidRequest(
                        "mid-run steering is supported for Native Rust and ACP agent runs"
                            .to_string(),
                    )
                })?
        };

        tx.send(message.clone())
            .await
            .map_err(|_| BurlError::InvalidState("agent steering channel closed".to_string()))?;

        let _ = self
            .emit_event(job_id, EventPayload::SteeringInjected { message })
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
    ) -> Result<Job> {
        let sender = {
            let mut map = self.pending_approvals.write().await;
            map.remove(&(job_id, request_id.clone()))
        }
        .ok_or_else(|| {
            BurlError::InvalidState(format!("no pending approval request '{request_id}'"))
        })?;

        let _ = self
            .emit_event(
                job_id,
                EventPayload::ApprovalResolved {
                    request_id: request_id.clone(),
                    approved: req.approved,
                    note: req.note.clone(),
                },
            )
            .await;

        let _ = sender.send(ApprovalDecision {
            approved: req.approved,
            note: req.note,
        });

        let job = self
            .store
            .get_job(job_id)
            .await?
            .ok_or(BurlError::JobNotFound(job_id))?;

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
    ) -> (AgentControl, mpsc::Receiver<ApprovalRequest>) {
        let cancel = CancellationToken::new();
        let (pause_tx, pause_rx) = watch::channel(false);
        let (steer_tx, steer_rx) = mpsc::channel::<String>(32);
        let (approval_tx, approval_rx) = mpsc::channel::<ApprovalRequest>(16);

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
            },
            approval_rx,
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
        resume_checkpoint: Option<String>,
        followup_prompt: Option<String>,
    ) {
        let job_id = job.id;
        info!(job_id = %job_id, agent = %job.agent, resuming = resume_checkpoint.is_some(), "starting job execution");

        let queued_cancel = {
            let mut map = self.queued_cancels.write().await;
            map.entry(job_id)
                .or_insert_with(CancellationToken::new)
                .clone()
        };

        // Enforce concurrency queue limit with cancellation-aware waiting
        let _concurrency_permit = if let Some(sem) = &self.concurrency_limit {
            match sem.clone().try_acquire_owned() {
                Ok(permit) => Some(permit),
                Err(_) => {
                    let _ = self
                        .emit_event(
                            job_id,
                            EventPayload::SystemNotice {
                                level: NoticeLevel::Info,
                                message: format!(
                                    "Queued: waiting for an open execution slot (max concurrency: {})",
                                    self.max_concurrent_jobs
                                ),
                            },
                        )
                        .await;

                    tokio::select! {
                        _ = queued_cancel.cancelled() => {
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
                        permit = sem.clone().acquire_owned() => {
                            match permit {
                                Ok(p) => Some(p),
                                Err(_) => {
                                    self.queued_cancels.write().await.remove(&job_id);
                                    return;
                                }
                            }
                        }
                    }
                }
            }
        } else {
            None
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
                };

                match self.runner.provision(&run_spec).await {
                    Ok(h) => h,
                    Err(e) => {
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
                                Some(JobStatus::Provisioning),
                                JobStatus::Failed,
                                Some("Workspace provisioning failed".to_string()),
                                None,
                                Some(&msg),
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

        {
            let mut ws = self.workspaces.write().await;
            ws.insert(job_id, handle.clone());
        }

        match job.agent {
            AgentKind::Acp => {
                self.execute_acp_job(&job, &handle).await;
            }
            AgentKind::Native => {
                self.execute_native_job(&job, &handle, resume_checkpoint, followup_prompt)
                    .await;
            }
            _ => {
                self.execute_cli_job(&job, &handle).await;
            }
        }

        self.active_controls.write().await.remove(&job_id);
        self.pending_approvals
            .write()
            .await
            .retain(|(jid, _), _| *jid != job_id);
        self.cancelled_jobs.write().await.remove(&job_id);
        info!(job_id = %job_id, "job execution finished");
    }

    async fn execute_acp_job(self: &Arc<Self>, job: &Job, handle: &WorkspaceHandle) {
        let job_id = job.id;
        let (control, mut approval_rx) = self.register_control(job_id, job.require_approval).await;

        let _ = self
            .transition_status(
                job_id,
                Some(JobStatus::Provisioning),
                JobStatus::Running,
                Some("ACP agent session running".to_string()),
                None,
                None,
            )
            .await;

        let (tx, mut rx) = mpsc::channel::<EventPayload>(256);
        let job_clone = job.clone();
        let ws_path = handle.path.clone();
        let acp_task = tokio::spawn(async move {
            burl_agent::acp::run_acp_job(&job_clone, ws_path, tx, control).await
        });

        let mut events_open = true;
        let mut approvals_open = true;
        while events_open || approvals_open {
            tokio::select! {
                ev = rx.recv(), if events_open => {
                    match ev {
                        Some(payload) => {
                            if let Err(e) = self.emit_event(job_id, payload).await {
                                warn!(job_id = %job_id, error = %e, "failed to persist ACP event");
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
        self.finalize_structured_run(job_id, res).await;
    }

    async fn execute_native_job(
        self: &Arc<Self>,
        job: &Job,
        handle: &WorkspaceHandle,
        resume_checkpoint: Option<String>,
        followup_prompt: Option<String>,
    ) {
        let job_id = job.id;
        let (control, mut approval_rx) = self.register_control(job_id, job.require_approval).await;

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

        let (tx, mut rx) = mpsc::channel::<NativeRuntimeUpdate>(256);
        let job_clone = job.clone();
        let ws_path = handle.path.clone();
        let native_task = tokio::spawn(async move {
            burl_agent::native::run_native_job(
                &job_clone,
                ws_path,
                resume_checkpoint,
                followup_prompt,
                tx,
                control,
            )
            .await
        });

        let mut updates_open = true;
        let mut approvals_open = true;
        while updates_open || approvals_open {
            tokio::select! {
                upd = rx.recv(), if updates_open => {
                    match upd {
                        Some(NativeRuntimeUpdate::Event(payload)) => {
                            if let Err(e) = self.emit_event(job_id, payload).await {
                                warn!(job_id = %job_id, error = %e, "failed to persist native agent event");
                            }
                        }
                        Some(NativeRuntimeUpdate::Checkpoint(cp_json)) => {
                            let safe_cp = serde_json::from_str::<serde_json::Value>(&cp_json)
                                .map(|val| self.redactor.redact_json(val).to_string())
                                .unwrap_or_else(|_| self.redactor.redact_str(&cp_json));
                            if let Err(e) = self.store.save_checkpoint(job_id, &safe_cp).await {
                                warn!(job_id = %job_id, error = %e, "failed to save turn checkpoint");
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
        self.finalize_structured_run(job_id, res).await;
    }

    async fn finalize_structured_run(
        &self,
        job_id: Uuid,
        join_res: std::result::Result<Result<()>, tokio::task::JoinError>,
    ) {
        let was_cancelled = self.is_cancelled(job_id).await;
        match join_res {
            Ok(Ok(())) => {
                if was_cancelled {
                    let _ = self
                        .transition_status(
                            job_id,
                            Some(JobStatus::Running),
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
                            Some(JobStatus::Running),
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
                            Some(JobStatus::Running),
                            JobStatus::Cancelled,
                            Some("Job cancelled by user".to_string()),
                            None,
                            None,
                        )
                        .await;
                } else {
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
                            Some(JobStatus::Running),
                            JobStatus::Failed,
                            Some(msg.clone()),
                            Some(1),
                            Some(&msg),
                        )
                        .await;
                }
            }
            Err(e) => {
                let msg = format!("Agent task panicked: {e}");
                let _ = self
                    .transition_status(
                        job_id,
                        Some(JobStatus::Running),
                        JobStatus::Failed,
                        Some(msg.clone()),
                        Some(1),
                        Some(&msg),
                    )
                    .await;
            }
        }
    }

    async fn execute_cli_job(&self, job: &Job, handle: &WorkspaceHandle) {
        let job_id = job.id;
        let launch_spec = match burl_agent::build_launch_spec(job, handle.path.clone()) {
            Ok(spec) => spec,
            Err(e) => {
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
                        Some(JobStatus::Provisioning),
                        JobStatus::Failed,
                        Some("Agent launch configuration failed".to_string()),
                        None,
                        Some(&msg),
                    )
                    .await;
                return;
            }
        };

        let _ = self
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
            .await;

        let mut running = match self.runner.start(handle, launch_spec).await {
            Ok(proc_handle) => proc_handle,
            Err(e) => {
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
                        Some(JobStatus::Provisioning),
                        JobStatus::Failed,
                        Some("Failed to start agent process".to_string()),
                        None,
                        Some(&msg),
                    )
                    .await;
                return;
            }
        };

        let _ = self
            .transition_status(
                job_id,
                Some(JobStatus::Provisioning),
                JobStatus::Running,
                Some("Agent process running".to_string()),
                None,
                None,
            )
            .await;

        let mut delta_buf = DeltaCoalescer::default();
        let mut flush_tick = tokio::time::interval(std::time::Duration::from_millis(60));
        flush_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        loop {
            tokio::select! {
                chunk_opt = running.output_rx.recv() => {
                    let Some(chunk) = chunk_opt else {
                        break;
                    };
                    let events = burl_agent::parse_output_line(job.agent, chunk.stream, &chunk.line);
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
                                if let Err(e) = self.emit_event(job_id, other).await {
                                    warn!(job_id = %job_id, error = %e, "failed to persist job event");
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
        let was_cancelled = self.is_cancelled(job_id).await;

        match exit_res {
            Ok(Ok(code)) => {
                if was_cancelled {
                    let _ = self
                        .transition_status(
                            job_id,
                            Some(JobStatus::Running),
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
                            Some(JobStatus::Running),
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
                            Some(JobStatus::Running),
                            JobStatus::Failed,
                            Some(msg.clone()),
                            code,
                            Some(&msg),
                        )
                        .await;
                }
            }
            Ok(Err(e)) => {
                let msg = format!("Process wait failed: {e}");
                let _ = self
                    .transition_status(
                        job_id,
                        Some(JobStatus::Running),
                        JobStatus::Failed,
                        Some(msg.clone()),
                        None,
                        Some(&msg),
                    )
                    .await;
            }
            Err(_) => {
                let msg = "Process monitor channel closed unexpectedly".to_string();
                let _ = self
                    .transition_status(
                        job_id,
                        Some(JobStatus::Running),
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

        if let Some(tok) = self.queued_cancels.read().await.get(&job_id) {
            tok.cancel();
        }
        if let Some(ctrl) = self.active_controls.read().await.get(&job_id) {
            ctrl.cancel.cancel();
        }
        self.runner.cancel(job_id).await?;

        self.store
            .get_job(job_id)
            .await?
            .ok_or(BurlError::JobNotFound(job_id))
    }

    pub async fn retry_job(self: &Arc<Self>, job_id: Uuid) -> Result<Job> {
        let existing = self
            .store
            .get_job(job_id)
            .await?
            .ok_or(BurlError::JobNotFound(job_id))?;

        let req = CreateJobRequest {
            title: Some(existing.title),
            prompt: existing.prompt,
            agent: existing.agent,
            repo_path: Some(existing.repo_path),
            base_branch: existing.base_branch,
            command_override: existing.command_override,
            model: existing.model,
            require_approval: existing.require_approval,
            max_turns: existing.max_turns,
            max_cost_usd: existing.max_cost_usd,
        };

        self.create_and_start_job(req).await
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

        let handle = self.workspaces.write().await.remove(&job_id);
        if let Some(h) = handle {
            let _ = self.runner.cleanup(&h).await;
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
}
