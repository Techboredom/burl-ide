use crate::notify::Notifier;
use crate::pty::PtyManager;
use burl_agent::control::{AgentControl, ApprovalDecision, ApprovalRequest};
use burl_agent::native::NativeRuntimeUpdate;
use burl_core::{
    AgentKind, ApprovalDecisionRequest, BurlError, CreateJobRequest, DashboardEvent, EventPayload,
    Job, JobEvent, JobRunner, JobStatus, NoticeLevel, Result, ResumeJobRequest, RunSpec,
    SteerJobRequest, WorkspaceHandle,
};
use burl_store::JobStore;
use chrono::Utc;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::{broadcast, mpsc, oneshot, watch, RwLock};
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};
use uuid::Uuid;

const JOB_CHANNEL_CAPACITY: usize = 2048;
const DASHBOARD_CHANNEL_CAPACITY: usize = 512;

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
    default_repo_path: PathBuf,
    job_channels: RwLock<HashMap<Uuid, broadcast::Sender<JobEvent>>>,
    dashboard_tx: broadcast::Sender<DashboardEvent>,
    cancelled_jobs: RwLock<HashSet<Uuid>>,
    active_controls: RwLock<HashMap<Uuid, ActiveControl>>,
    pending_approvals: RwLock<HashMap<(Uuid, String), oneshot::Sender<ApprovalDecision>>>,
    workspaces: RwLock<HashMap<Uuid, WorkspaceHandle>>,
}

impl JobManager {
    pub fn new(
        store: JobStore,
        runner: Arc<dyn JobRunner>,
        runner_name: &'static str,
        default_repo_path: PathBuf,
        pty: Arc<PtyManager>,
        notifier: Notifier,
    ) -> Arc<Self> {
        let (dashboard_tx, _) = broadcast::channel(DASHBOARD_CHANNEL_CAPACITY);
        Arc::new(Self {
            store,
            runner,
            runner_name,
            pty,
            notifier,
            default_repo_path,
            job_channels: RwLock::new(HashMap::new()),
            dashboard_tx,
            cancelled_jobs: RwLock::new(HashSet::new()),
            active_controls: RwLock::new(HashMap::new()),
            pending_approvals: RwLock::new(HashMap::new()),
            workspaces: RwLock::new(HashMap::new()),
        })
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

        let event = self.store.append_event(job_id, payload).await?;
        {
            let map = self.job_channels.read().await;
            if let Some(tx) = map.get(&job_id) {
                let _ = tx.send(event.clone());
            }
        }

        if let Some((turns, input_tokens, output_tokens, cost)) = usage_update {
            if let Ok(updated) = self
                .store
                .update_job_telemetry(job_id, turns, input_tokens, output_tokens, cost)
                .await
            {
                let _ = self
                    .dashboard_tx
                    .send(DashboardEvent::JobUpdated { job: updated });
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
                error_message,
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
        let job = self
            .store
            .get_job(job_id)
            .await?
            .ok_or(BurlError::JobNotFound(job_id))?;

        let path = job
            .workspace_path
            .as_deref()
            .filter(|p| !p.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(&job.repo_path));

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

        let repo_path = req
            .repo_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| self.default_repo_path.display().to_string());

        let title = req
            .title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| derive_title(&req.prompt));

        let job = Job {
            id: Uuid::new_v4(),
            title,
            prompt: req.prompt,
            agent: req.agent,
            repo_path,
            base_branch: req.base_branch.filter(|s| !s.trim().is_empty()),
            worktree_branch: None,
            workspace_path: None,
            command_override: req.command_override.filter(|s| !s.trim().is_empty()),
            model: req.model.filter(|s| !s.trim().is_empty()),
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
        };

        self.store.create_job(&job).await?;
        {
            let mut map = self.job_channels.write().await;
            map.entry(job.id)
                .or_insert_with(|| broadcast::channel(JOB_CHANNEL_CAPACITY).0);
        }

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

        if self.is_cancelled(job_id).await {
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
                            if let Err(e) = self.store.save_checkpoint(job_id, &cp_json).await {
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

        while let Some(chunk) = running.output_rx.recv().await {
            let events = burl_agent::parse_output_line(job.agent, chunk.stream, &chunk.line);
            for payload in events {
                if let Err(e) = self.emit_event(job_id, payload).await {
                    warn!(job_id = %job_id, error = %e, "failed to persist job event");
                }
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
