use crate::redact::SecretRedactor;
use crate::repos;
use crate::settings::SettingsService;
use async_trait::async_trait;
use axum::extract::ws::{Message, WebSocket};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use burl_core::{
    node_matches_assignment, normalize_queue_name, normalize_runner_tags, sha256_hex,
    AuthTerminalSpec, BurlError, ContainerExecResult, ContainerExecSpec, ExecOutput, JobRunner,
    LaunchSpec, NodeToServer, OutputChunk, PreviewEndpoint, RecoveredJob, RemoteTerminal, Result,
    RunSpec, RunnerNode, RunnerNodeRuntimeUpdate, RunnerNodeStatus, RunningProcess, ServerToNode,
    WorkspaceHandle, DEFAULT_QUEUE_NAME,
};
use burl_store::JobStore;
use futures_util::{SinkExt, StreamExt};
use ring::rand::{SecureRandom, SystemRandom};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot, Notify, RwLock};
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};
use uuid::Uuid;

const NODE_HEARTBEAT_PING_SECS: u64 = 25;
const NODE_RPC_TIMEOUT_SECS: u64 = 180;
const NODE_PROVISION_WAIT_SECS: u64 = 120;

/// Generates a new node enrollment token (`burl_node_<hex>`), its SHA-256 hash, and display prefix.
pub fn generate_node_token() -> Result<(String, String, String)> {
    let rng = SystemRandom::new();
    let mut bytes = [0u8; 24];
    rng.fill(&mut bytes)
        .map_err(|_| BurlError::Runner("failed generating random node token".to_string()))?;
    let mut hex = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    let raw = format!("burl_node_{hex}");
    let hash = sha256_hex(raw.as_bytes());
    let prefix = raw.chars().take(16).collect::<String>();
    Ok((raw, hash, prefix))
}

#[derive(Debug, Clone)]
struct ConnectedNode {
    node_id: Uuid,
    name: String,
    tags: Vec<String>,
    assigned_queues: Vec<String>,
    assigned_users: Vec<String>,
    executor: String,
    max_concurrency: u32,
    draining: bool,
    container_cli: Option<String>,
    tx: mpsc::Sender<ServerToNode>,
    active_jobs: HashSet<Uuid>,
    shutdown: CancellationToken,
}

#[derive(Debug, Clone)]
pub struct JobNodeBinding {
    pub node_id: Uuid,
    pub node_name: String,
    pub workspace_path: String,
    pub branch: Option<String>,
    pub is_worktree: bool,
}

struct ActiveRemoteJobStream {
    output_tx: mpsc::Sender<OutputChunk>,
    exit_tx: Option<oneshot::Sender<Result<Option<i32>>>>,
}

struct ActiveRemotePty {
    node_id: Uuid,
    output_tx: mpsc::Sender<Vec<u8>>,
}

type ProvisionOutcome = std::result::Result<WorkspaceHandle, String>;
type ExecOutcome = std::result::Result<ExecOutput, String>;
type ContainerExecOutcome = std::result::Result<ContainerExecResult, String>;
type SyncBundleOutcome = std::result::Result<(), String>;

/// Control-plane registry, scheduler, and RPC multiplexer for connected remote `burl node` daemons.
pub struct NodeFleet {
    store: JobStore,
    settings: Arc<SettingsService>,
    redactor: Arc<SecretRedactor>,
    control_plane_url: String,
    node_workspaces_dir: PathBuf,
    connected: RwLock<HashMap<Uuid, ConnectedNode>>,
    job_bindings: RwLock<HashMap<Uuid, JobNodeBinding>>,
    pending_provision: RwLock<HashMap<Uuid, oneshot::Sender<ProvisionOutcome>>>,
    pending_exec: RwLock<HashMap<Uuid, oneshot::Sender<ExecOutcome>>>,
    pending_container_exec: RwLock<HashMap<Uuid, oneshot::Sender<ContainerExecOutcome>>>,
    pending_sync_bundle: RwLock<HashMap<Uuid, oneshot::Sender<SyncBundleOutcome>>>,
    active_streams: RwLock<HashMap<Uuid, ActiveRemoteJobStream>>,
    active_ptys: RwLock<HashMap<Uuid, ActiveRemotePty>>,
    wait_notify: Arc<Notify>,
    scheduler: RwLock<Option<Arc<crate::scheduler::FairJobScheduler>>>,
    /// Exact submit-time `actor.username` keyed by `job_id` so dispatch-time node allowlist checks
    /// use the exact same identity as submit-time validation (including synthetic/forge actors).
    job_owner_usernames: RwLock<HashMap<Uuid, String>>,
}

impl NodeFleet {
    pub fn new(
        store: JobStore,
        settings: Arc<SettingsService>,
        redactor: Arc<SecretRedactor>,
        control_plane_url: String,
        node_workspaces_dir: PathBuf,
    ) -> Arc<Self> {
        let _ = std::fs::create_dir_all(&node_workspaces_dir);
        Arc::new(Self {
            store,
            settings,
            redactor,
            control_plane_url: control_plane_url.trim_end_matches('/').to_string(),
            node_workspaces_dir,
            connected: RwLock::new(HashMap::new()),
            job_bindings: RwLock::new(HashMap::new()),
            pending_provision: RwLock::new(HashMap::new()),
            pending_exec: RwLock::new(HashMap::new()),
            pending_container_exec: RwLock::new(HashMap::new()),
            pending_sync_bundle: RwLock::new(HashMap::new()),
            active_streams: RwLock::new(HashMap::new()),
            active_ptys: RwLock::new(HashMap::new()),
            wait_notify: Arc::new(Notify::new()),
            scheduler: RwLock::new(None),
            job_owner_usernames: RwLock::new(HashMap::new()),
        })
    }

    /// Attaches the job scheduler so live compute-node queue capacities automatically inform
    /// dedicated-queue concurrency caps.
    pub async fn attach_scheduler(&self, scheduler: Arc<crate::scheduler::FairJobScheduler>) {
        *self.scheduler.write().await = Some(scheduler);
        self.refresh_scheduler_queue_capacities().await;
    }

    pub async fn register_job_owner_username(&self, job_id: Uuid, username: String) {
        let trimmed = username.trim();
        if !trimmed.is_empty() {
            self.job_owner_usernames
                .write()
                .await
                .insert(job_id, trimmed.to_string());
        }
    }

    pub async fn clear_job_owner_username(&self, job_id: Uuid) {
        self.job_owner_usernames.write().await.remove(&job_id);
    }

    async fn refresh_scheduler_queue_capacities(&self) {
        let maybe_sched = self.scheduler.read().await.clone();
        let Some(sched) = maybe_sched else {
            return;
        };
        let connected = self.connected.read().await;
        let mut caps: HashMap<String, usize> = HashMap::new();
        for node in connected.values() {
            if node.draining {
                continue;
            }
            let conc = node.max_concurrency.max(1) as usize;
            for q in &node.assigned_queues {
                if let Some(norm) = normalize_queue_name(q) {
                    if norm != DEFAULT_QUEUE_NAME {
                        *caps.entry(norm).or_insert(0) += conc;
                    }
                }
            }
        }
        drop(connected);
        sched.set_queue_node_capacities(caps);
    }

    pub fn settings(&self) -> &Arc<SettingsService> {
        &self.settings
    }

    pub fn redactor(&self) -> &Arc<SecretRedactor> {
        &self.redactor
    }

    pub fn control_plane_url(&self) -> &str {
        &self.control_plane_url
    }

    pub fn node_workspace_mirror_dir(&self, job_id: Uuid) -> PathBuf {
        self.node_workspaces_dir.join(job_id.to_string())
    }

    /// Returns all enrolled compute nodes enriched with live connection status and active job counts.
    pub async fn list_nodes_with_live_state(&self) -> Result<Vec<RunnerNode>> {
        let mut nodes = self.store.list_runner_nodes().await?;
        let connected = self.connected.read().await;
        for node in &mut nodes {
            if let Some(live) = connected.get(&node.id) {
                node.active_jobs = live.active_jobs.len() as u32;
                node.status = if live.draining || node.draining {
                    RunnerNodeStatus::Draining
                } else {
                    RunnerNodeStatus::Online
                };
            } else {
                node.active_jobs = 0;
                node.status = RunnerNodeStatus::Offline;
            }
        }
        Ok(nodes)
    }

    /// Returns count of currently connected (online + draining) nodes.
    pub async fn connected_node_count(&self) -> usize {
        self.connected.read().await.len()
    }

    /// Syncs admin DB edits (name, tags, assigned_queues, assigned_users, max_concurrency, draining) to a live connected node.
    pub async fn sync_node_config(&self, updated: &RunnerNode) {
        {
            let mut connected = self.connected.write().await;
            if let Some(live) = connected.get_mut(&updated.id) {
                live.name = updated.name.clone();
                live.tags = updated.tags.clone();
                live.assigned_queues = updated.assigned_queues.clone();
                live.assigned_users = updated.assigned_users.clone();
                live.max_concurrency = updated.max_concurrency;
                live.draining = updated.draining;
            }
        }
        self.refresh_scheduler_queue_capacities().await;
        self.wait_notify.notify_waiters();
    }

    /// Force-disconnects a node (for example, when deleted/revoked by an Admin).
    pub async fn disconnect_node(&self, node_id: Uuid) {
        let shutdown = {
            let connected = self.connected.read().await;
            connected.get(&node_id).map(|c| c.shutdown.clone())
        };
        if let Some(tok) = shutdown {
            tok.cancel();
        }
    }

    pub async fn job_binding(&self, job_id: Uuid) -> Option<JobNodeBinding> {
        self.job_bindings.read().await.get(&job_id).cloned()
    }

    pub async fn is_job_assigned(&self, job_id: Uuid) -> bool {
        self.job_bindings.read().await.contains_key(&job_id)
    }

    pub async fn is_job_node_connected(&self, job_id: Uuid) -> bool {
        let Some(binding) = self.job_binding(job_id).await else {
            return false;
        };
        self.connected.read().await.contains_key(&binding.node_id)
    }

    /// Returns whether the remote node currently assigned to `job_id` has Docker/Podman available.
    pub async fn assigned_node_has_container_cli(&self, job_id: Uuid) -> bool {
        let Some(binding) = self.job_binding(job_id).await else {
            return false;
        };
        let connected = self.connected.read().await;
        connected
            .get(&binding.node_id)
            .is_some_and(|n| n.container_cli.is_some())
    }

    /// Releases the concurrency slot held by `job_id` on its assigned node when the job finishes.
    pub async fn release_job_slot(&self, job_id: Uuid) {
        let mut released = false;
        {
            let mut connected = self.connected.write().await;
            for node in connected.values_mut() {
                if node.active_jobs.remove(&job_id) {
                    released = true;
                }
            }
        }
        if released {
            self.wait_notify.notify_waiters();
        }
    }

    /// Atomically picks and reserves the least-loaded eligible connected node matching
    /// `required_tags`, `job_queue`, and exclusive `assigned_users` access control.
    pub async fn try_reserve_node(
        &self,
        job_id: Uuid,
        required_tags: &[String],
        job_queue: Option<&str>,
        owner_user_id: Option<Uuid>,
        owner_username: Option<&str>,
    ) -> Option<(Uuid, String, String, mpsc::Sender<ServerToNode>)> {
        let mut connected = self.connected.write().await;
        let best_id = connected
            .values()
            .filter(|n| {
                !n.draining
                    && (n.active_jobs.len() as u32) < n.max_concurrency.max(1)
                    && node_matches_assignment(
                        &n.name,
                        &n.tags,
                        &n.assigned_queues,
                        &n.assigned_users,
                        required_tags,
                        job_queue,
                        owner_user_id,
                        owner_username,
                    )
            })
            .min_by(|a, b| {
                let a_load = a.active_jobs.len() as u64 * 1000 / (a.max_concurrency.max(1) as u64);
                let b_load = b.active_jobs.len() as u64 * 1000 / (b.max_concurrency.max(1) as u64);
                a_load
                    .cmp(&b_load)
                    .then_with(|| a.active_jobs.len().cmp(&b.active_jobs.len()))
                    .then_with(|| a.name.cmp(&b.name))
            })
            .map(|n| n.node_id)?;

        let node = connected.get_mut(&best_id)?;
        node.active_jobs.insert(job_id);
        Some((
            node.node_id,
            node.name.clone(),
            node.executor.clone(),
            node.tx.clone(),
        ))
    }

    /// Waits up to `timeout` for a matching compute node with free capacity to become available.
    #[allow(clippy::too_many_arguments)]
    pub async fn wait_and_reserve_node(
        &self,
        job_id: Uuid,
        required_tags: &[String],
        job_queue: Option<&str>,
        owner_user_id: Option<Uuid>,
        owner_username: Option<&str>,
        timeout: Duration,
    ) -> Result<(Uuid, String, String, mpsc::Sender<ServerToNode>)> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if let Some(reserved) = self
                .try_reserve_node(
                    job_id,
                    required_tags,
                    job_queue,
                    owner_user_id,
                    owner_username,
                )
                .await
            {
                return Ok(reserved);
            }

            // Check quickly if no enrolled nodes at all exist when waiting would be futile,
            // or keep waiting until deadline in case a node is reconnecting or finishing a job.
            let now = tokio::time::Instant::now();
            if now >= deadline {
                let connected = self.connected.read().await;
                let total_online = connected.len();
                let mut criteria = Vec::new();
                if let Some(q) = job_queue.and_then(normalize_queue_name) {
                    if q != DEFAULT_QUEUE_NAME {
                        criteria.push(format!("queue '{q}'"));
                    }
                }
                if !required_tags.is_empty() {
                    criteria.push(format!("tags [{}]", required_tags.join(", ")));
                }
                let desc = if criteria.is_empty() {
                    "an authorized online compute node".to_string()
                } else {
                    format!(
                        "an authorized compute node matching {}",
                        criteria.join(" and ")
                    )
                };
                return Err(BurlError::Runner(format!(
                    "timed out waiting for {desc} ({total_online} node(s) currently connected). Enroll/assign a node or check node queue & user permissions"
                )));
            }

            let remaining = deadline.saturating_duration_since(now);
            let wait_for = remaining.min(Duration::from_secs(2));
            let _ = tokio::time::timeout(wait_for, self.wait_notify.notified()).await;
        }
    }

    /// Sends a `ProvisionJob` RPC to the reserved node and awaits its `ProvisionResult`.
    #[allow(clippy::too_many_arguments)]
    pub async fn provision_on_node(
        &self,
        job_id: Uuid,
        node_id: Uuid,
        node_name: &str,
        node_executor: &str,
        tx: &mpsc::Sender<ServerToNode>,
        repo_url: Option<String>,
        repo_path: String,
        base_branch: Option<String>,
        bundle_download_url: Option<String>,
        bundle_token: Option<String>,
    ) -> Result<WorkspaceHandle> {
        let req_id = Uuid::new_v4();
        let (res_tx, res_rx) = oneshot::channel::<ProvisionOutcome>();
        self.pending_provision.write().await.insert(req_id, res_tx);

        let send_res = tx
            .send(ServerToNode::ProvisionJob {
                req_id,
                job_id,
                repo_url,
                repo_path: repo_path.clone(),
                base_branch: base_branch.clone(),
                bundle_download_url,
                bundle_token,
            })
            .await;
        if let Err(e) = send_res {
            self.pending_provision.write().await.remove(&req_id);
            self.release_job_slot(job_id).await;
            return Err(BurlError::Runner(format!(
                "compute node '{node_name}' disconnected before provisioning: {e}"
            )));
        }

        let outcome = match tokio::time::timeout(
            Duration::from_secs(NODE_RPC_TIMEOUT_SECS),
            res_rx,
        )
        .await
        {
            Ok(Ok(Ok(mut handle))) => {
                let binding = JobNodeBinding {
                    node_id,
                    node_name: node_name.to_string(),
                    workspace_path: handle.path.display().to_string(),
                    branch: handle.branch.clone(),
                    is_worktree: handle.is_worktree,
                };
                self.job_bindings.write().await.insert(job_id, binding);
                let base_note = format!(
                    "Scheduled on compute node '{}' (executor: {})",
                    node_name, node_executor
                );
                handle.note = Some(match handle.note.take() {
                    Some(extra) if !extra.trim().is_empty() => format!("{base_note} — {extra}"),
                    _ => base_note,
                });
                Ok(handle)
            }
            Ok(Ok(Err(err))) => Err(BurlError::Runner(format!(
                "compute node '{node_name}' failed provisioning workspace: {err}"
            ))),
            Ok(Err(_)) => Err(BurlError::Runner(format!(
                "compute node '{node_name}' disconnected during workspace provisioning"
            ))),
            Err(_) => {
                self.pending_provision.write().await.remove(&req_id);
                Err(BurlError::Runner(format!(
                    "timed out waiting for compute node '{node_name}' to provision workspace"
                )))
            }
        };

        if outcome.is_err() {
            self.release_job_slot(job_id).await;
        }
        outcome
    }

    pub async fn start_on_node(
        &self,
        handle: &WorkspaceHandle,
        launch: LaunchSpec,
    ) -> Result<RunningProcess> {
        let binding = self.job_binding(handle.job_id).await.ok_or_else(|| {
            BurlError::Runner(format!("job {} is not assigned to a remote node", handle.job_id))
        })?;
        let tx = {
            let connected = self.connected.read().await;
            connected
                .get(&binding.node_id)
                .map(|n| n.tx.clone())
                .ok_or_else(|| {
                    BurlError::Runner(format!(
                        "assigned compute node '{}' is offline",
                        binding.node_name
                    ))
                })?
        };

        let (output_tx, output_rx) = mpsc::channel::<OutputChunk>(256);
        let (exit_tx, exit_rx) = oneshot::channel::<Result<Option<i32>>>();
        self.active_streams.write().await.insert(
            handle.job_id,
            ActiveRemoteJobStream {
                output_tx,
                exit_tx: Some(exit_tx),
            },
        );

        let send_res = tx
            .send(ServerToNode::StartJob {
                job_id: handle.job_id,
                workspace_path: binding.workspace_path.clone(),
                program: launch.program,
                args: launch.args,
                env: launch.env,
                cwd: launch.cwd.display().to_string(),
            })
            .await;

        if let Err(e) = send_res {
            self.active_streams.write().await.remove(&handle.job_id);
            self.release_job_slot(handle.job_id).await;
            return Err(BurlError::Runner(format!(
                "failed sending StartJob to compute node '{}': {e}",
                binding.node_name
            )));
        }

        Ok(RunningProcess { output_rx, exit_rx })
    }

    pub async fn cancel_on_node(&self, job_id: Uuid) -> Result<()> {
        let Some(binding) = self.job_binding(job_id).await else {
            return Ok(());
        };
        let tx = {
            let connected = self.connected.read().await;
            connected.get(&binding.node_id).map(|n| n.tx.clone())
        };
        if let Some(tx) = tx {
            let _ = tx.send(ServerToNode::CancelJob { job_id }).await;
        }
        self.release_job_slot(job_id).await;
        Ok(())
    }

    pub async fn cleanup_on_node(&self, handle: &WorkspaceHandle) -> Result<()> {
        let binding = self.job_bindings.write().await.remove(&handle.job_id);
        self.release_job_slot(handle.job_id).await;

        if let Some(binding) = binding {
            let tx = {
                let connected = self.connected.read().await;
                connected.get(&binding.node_id).map(|n| n.tx.clone())
            };
            if let Some(tx) = tx {
                let _ = tx
                    .send(ServerToNode::CleanupJob {
                        job_id: handle.job_id,
                        workspace_path: binding.workspace_path,
                        branch: binding.branch,
                        is_worktree: binding.is_worktree,
                    })
                    .await;
            }
        }

        // Remove any local control-plane git bundle mirror too.
        let mirror = self.node_workspace_mirror_dir(handle.job_id);
        if mirror.exists() {
            let _ = tokio::fs::remove_dir_all(&mirror).await;
        }
        Ok(())
    }

    /// Requests the assigned remote node to bundle its job workspace and upload it to the control plane
    /// so diffs, file viewing, and Apply-to-Project keep working even after the node disconnects.
    pub async fn sync_job_bundle(&self, job_id: Uuid) -> Result<bool> {
        let Some(binding) = self.job_binding(job_id).await else {
            return Ok(false);
        };
        let tx = {
            let connected = self.connected.read().await;
            connected.get(&binding.node_id).map(|n| n.tx.clone())
        };
        let Some(tx) = tx else {
            return Ok(false);
        };

        let req_id = Uuid::new_v4();
        let (res_tx, res_rx) = oneshot::channel::<SyncBundleOutcome>();
        self.pending_sync_bundle.write().await.insert(req_id, res_tx);

        let upload_url = format!("{}/api/v1/nodes/jobs/{job_id}/bundle", self.control_plane_url);
        let bundle_token = self.settings.derive_job_bundle_token(job_id);

        if tx
            .send(ServerToNode::SyncBundle {
                req_id,
                job_id,
                workspace_path: binding.workspace_path,
                branch: binding.branch,
                upload_bundle_url: upload_url,
                bundle_token,
            })
            .await
            .is_err()
        {
            self.pending_sync_bundle.write().await.remove(&req_id);
            return Ok(false);
        }

        match tokio::time::timeout(Duration::from_secs(90), res_rx).await {
            Ok(Ok(Ok(()))) => Ok(true),
            Ok(Ok(Err(e))) => Err(BurlError::Runner(format!(
                "compute node '{}' bundle sync failed: {e}",
                binding.node_name
            ))),
            Ok(Err(_)) => Ok(false),
            Err(_) => {
                self.pending_sync_bundle.write().await.remove(&req_id);
                Err(BurlError::Runner(format!(
                    "timed out syncing workspace bundle from compute node '{}'",
                    binding.node_name
                )))
            }
        }
    }

    pub async fn exec_command_on_node(
        &self,
        job_id: Uuid,
        cmd: Vec<String>,
        stdin: Option<Vec<u8>>,
    ) -> Result<Option<ExecOutput>> {
        let Some(binding) = self.job_binding(job_id).await else {
            return Ok(None);
        };
        let tx = {
            let connected = self.connected.read().await;
            connected.get(&binding.node_id).map(|n| n.tx.clone())
        };
        let Some(tx) = tx else {
            return Err(BurlError::InvalidState(format!(
                "compute node '{}' is currently offline",
                binding.node_name
            )));
        };

        let req_id = Uuid::new_v4();
        let (res_tx, res_rx) = oneshot::channel::<ExecOutcome>();
        self.pending_exec.write().await.insert(req_id, res_tx);

        let stdin_b64 = stdin.map(|b| BASE64.encode(b));
        if tx
            .send(ServerToNode::ExecCommand {
                req_id,
                job_id,
                cmd,
                stdin_b64,
            })
            .await
            .is_err()
        {
            self.pending_exec.write().await.remove(&req_id);
            return Err(BurlError::InvalidState(format!(
                "compute node '{}' disconnected",
                binding.node_name
            )));
        }

        match tokio::time::timeout(Duration::from_secs(60), res_rx).await {
            Ok(Ok(Ok(out))) => Ok(Some(out)),
            Ok(Ok(Err(err))) => Err(BurlError::Runner(err)),
            Ok(Err(_)) => Err(BurlError::Runner(format!(
                "compute node '{}' disconnected during command execution",
                binding.node_name
            ))),
            Err(_) => {
                self.pending_exec.write().await.remove(&req_id);
                Err(BurlError::Runner(format!(
                    "timed out waiting for workspace command on compute node '{}'",
                    binding.node_name
                )))
            }
        }
    }

    pub async fn run_ephemeral_container_on_node(
        &self,
        spec: ContainerExecSpec,
    ) -> Result<ContainerExecResult> {
        let binding = self.job_binding(spec.job_id).await.ok_or_else(|| {
            BurlError::InvalidState("job is not assigned to a remote compute node".to_string())
        })?;
        let tx = {
            let connected = self.connected.read().await;
            connected
                .get(&binding.node_id)
                .map(|n| n.tx.clone())
                .ok_or_else(|| {
                    BurlError::InvalidState(format!(
                        "compute node '{}' is offline",
                        binding.node_name
                    ))
                })?
        };

        let req_id = Uuid::new_v4();
        let (res_tx, res_rx) = oneshot::channel::<ContainerExecOutcome>();
        self.pending_container_exec
            .write()
            .await
            .insert(req_id, res_tx);

        let timeout_secs = spec.timeout_secs.clamp(5, 3600);
        if tx
            .send(ServerToNode::RunEphemeralContainer {
                req_id,
                job_id: spec.job_id,
                exec_id: spec.exec_id,
                image: spec.image,
                command: spec.command,
                workdir: spec.workdir,
                env: spec.env,
                timeout_secs,
                cpu_limit: spec.cpu_limit,
                memory_limit: spec.memory_limit,
            })
            .await
            .is_err()
        {
            self.pending_container_exec.write().await.remove(&req_id);
            return Err(BurlError::Runner(format!(
                "compute node '{}' disconnected before starting ephemeral container",
                binding.node_name
            )));
        }

        let wait_secs = timeout_secs.saturating_add(30);
        match tokio::time::timeout(Duration::from_secs(wait_secs), res_rx).await {
            Ok(Ok(Ok(res))) => Ok(res),
            Ok(Ok(Err(err))) => Err(BurlError::Runner(err)),
            Ok(Err(_)) => Err(BurlError::Runner(format!(
                "compute node '{}' disconnected while running ephemeral container",
                binding.node_name
            ))),
            Err(_) => {
                self.pending_container_exec.write().await.remove(&req_id);
                Err(BurlError::Runner(format!(
                    "timed out waiting for ephemeral container on compute node '{}'",
                    binding.node_name
                )))
            }
        }
    }

    pub async fn open_terminal_on_node(
        self: &Arc<Self>,
        job_id: Uuid,
        cols: u16,
        rows: u16,
    ) -> Result<Option<RemoteTerminal>> {
        let Some(binding) = self.job_binding(job_id).await else {
            return Ok(None);
        };
        let tx = {
            let connected = self.connected.read().await;
            connected.get(&binding.node_id).map(|n| n.tx.clone())
        };
        let Some(tx) = tx else {
            return Err(BurlError::InvalidState(format!(
                "compute node '{}' is offline",
                binding.node_name
            )));
        };

        let session_id = Uuid::new_v4();
        let (output_tx, output_rx) = mpsc::channel::<Vec<u8>>(256);
        let (input_tx, mut input_rx) = mpsc::channel::<Vec<u8>>(128);
        let (resize_tx, mut resize_rx) = mpsc::channel::<(u16, u16)>(32);

        self.active_ptys.write().await.insert(
            session_id,
            ActiveRemotePty {
                node_id: binding.node_id,
                output_tx,
            },
        );

        if tx
            .send(ServerToNode::PtyOpen {
                session_id,
                job_id,
                cols,
                rows,
            })
            .await
            .is_err()
        {
            self.active_ptys.write().await.remove(&session_id);
            return Err(BurlError::InvalidState(format!(
                "compute node '{}' disconnected",
                binding.node_name
            )));
        }

        let fleet = Arc::clone(self);
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    maybe_in = input_rx.recv() => {
                        match maybe_in {
                            Some(data) => {
                                if tx.send(ServerToNode::PtyInput {
                                    session_id,
                                    data_b64: BASE64.encode(&data),
                                }).await.is_err() {
                                    break;
                                }
                            }
                            None => break,
                        }
                    }
                    maybe_resize = resize_rx.recv() => {
                        match maybe_resize {
                            Some((cols, rows)) => {
                                if tx.send(ServerToNode::PtyResize { session_id, cols, rows }).await.is_err() {
                                    break;
                                }
                            }
                            None => break,
                        }
                    }
                }
            }
            let _ = tx.send(ServerToNode::PtyClose { session_id }).await;
            fleet.active_ptys.write().await.remove(&session_id);
        });

        Ok(Some(RemoteTerminal {
            output_rx,
            input_tx,
            resize_tx,
        }))
    }

    /// Handles an authenticated `burl node` WebSocket connection from start to disconnect.
    pub async fn handle_node_ws(
        self: Arc<Self>,
        node: RunnerNode,
        socket: WebSocket,
        server_shutdown: CancellationToken,
    ) {
        let node_id = node.id;
        let node_name = node.name.clone();
        let (mut ws_tx, mut ws_rx) = socket.split();
        let (out_tx, mut out_rx) = mpsc::channel::<ServerToNode>(256);
        let conn_shutdown = CancellationToken::new();

        // Replace any stale connection for this same node_id.
        {
            let mut connected = self.connected.write().await;
            if let Some(prev) = connected.insert(
                node_id,
                ConnectedNode {
                    node_id,
                    name: node.name.clone(),
                    tags: node.tags.clone(),
                    assigned_queues: node.assigned_queues.clone(),
                    assigned_users: node.assigned_users.clone(),
                    executor: node.executor.clone(),
                    max_concurrency: node.max_concurrency.max(1),
                    draining: node.draining,
                    container_cli: node.container_cli.clone(),
                    tx: out_tx.clone(),
                    active_jobs: HashSet::new(),
                    shutdown: conn_shutdown.clone(),
                },
            ) {
                prev.shutdown.cancel();
            }
        }
        self.refresh_scheduler_queue_capacities().await;
        self.wait_notify.notify_waiters();
        info!(node_id = %node_id, node = %node_name, "compute node connected");

        let mut ping_interval = tokio::time::interval(Duration::from_secs(NODE_HEARTBEAT_PING_SECS));
        ping_interval.tick().await;

        loop {
            tokio::select! {
                _ = server_shutdown.cancelled() => {
                    let _ = ws_tx.send(Message::Close(None)).await;
                    break;
                }
                _ = conn_shutdown.cancelled() => {
                    let _ = ws_tx.send(Message::Close(None)).await;
                    break;
                }
                _ = ping_interval.tick() => {
                    if let Ok(raw) = serde_json::to_string(&ServerToNode::Ping) {
                        if ws_tx.send(Message::Text(raw.into())).await.is_err() {
                            break;
                        }
                    }
                }
                maybe_out = out_rx.recv() => {
                    let Some(frame) = maybe_out else { break };
                    match serde_json::to_string(&frame) {
                        Ok(raw) => {
                            if ws_tx.send(Message::Text(raw.into())).await.is_err() {
                                break;
                            }
                        }
                        Err(e) => {
                            warn!(node_id = %node_id, error = %e, "failed serializing ServerToNode frame");
                        }
                    }
                }
                incoming = ws_rx.next() => {
                    match incoming {
                        Some(Ok(Message::Text(raw))) => {
                            match serde_json::from_str::<NodeToServer>(&raw) {
                                Ok(msg) => {
                                    self.handle_node_message(node_id, &out_tx, msg).await;
                                }
                                Err(e) => {
                                    warn!(node_id = %node_id, error = %e, "ignoring malformed NodeToServer frame");
                                }
                            }
                        }
                        Some(Ok(Message::Ping(payload))) => {
                            if ws_tx.send(Message::Pong(payload)).await.is_err() {
                                break;
                            }
                        }
                        Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                        _ => {}
                    }
                }
            }
        }

        // Clean up live state if this connection is still the active entry for `node_id`.
        let orphaned_jobs: Vec<Uuid> = {
            let mut connected = self.connected.write().await;
            let is_current = connected
                .get(&node_id)
                .is_some_and(|c| c.shutdown.is_cancelled() == conn_shutdown.is_cancelled());
            if is_current {
                connected
                    .remove(&node_id)
                    .map(|c| c.active_jobs.into_iter().collect())
                    .unwrap_or_default()
            } else {
                Vec::new()
            }
        };

        // Fail any active job streams that were running on this disconnected node.
        if !orphaned_jobs.is_empty() {
            let mut streams = self.active_streams.write().await;
            for jid in orphaned_jobs {
                if let Some(mut stream) = streams.remove(&jid) {
                    if let Some(exit_tx) = stream.exit_tx.take() {
                        let _ = exit_tx.send(Err(BurlError::Runner(format!(
                            "compute node '{node_name}' disconnected while job was running"
                        ))));
                    }
                }
            }
        }

        // Close any active remote PTYs attached to this node.
        {
            let mut ptys = self.active_ptys.write().await;
            ptys.retain(|_, p| p.node_id != node_id);
        }

        self.refresh_scheduler_queue_capacities().await;
        info!(node_id = %node_id, node = %node_name, "compute node disconnected");
    }

    async fn handle_node_message(
        &self,
        node_id: Uuid,
        out_tx: &mpsc::Sender<ServerToNode>,
        msg: NodeToServer,
    ) {
        match msg {
            NodeToServer::Hello {
                hostname,
                os,
                arch,
                version,
                executor,
                container_cli,
                available_agents,
                tags,
                max_concurrency,
                active_job_ids,
            } => {
                // Merge enrolled DB tags with node-advertised tags (admin can still override later via PATCH).
                let current_db = self.store.get_runner_node(node_id).await.ok().flatten();
                let mut merged_tags = current_db
                    .as_ref()
                    .map(|n| n.tags.clone())
                    .unwrap_or_default();
                for t in normalize_runner_tags(&tags) {
                    if !merged_tags.contains(&t) {
                        merged_tags.push(t);
                    }
                }
                let effective_concurrency = max_concurrency
                    .filter(|&c| c > 0)
                    .or_else(|| current_db.as_ref().map(|n| n.max_concurrency))
                    .unwrap_or(4);

                let runtime_update = RunnerNodeRuntimeUpdate {
                    executor: executor.clone(),
                    os: Some(os),
                    arch: Some(arch),
                    hostname: Some(hostname),
                    version: Some(version),
                    container_cli: container_cli.clone(),
                    available_agents,
                    tags: Some(merged_tags.clone()),
                    max_concurrency: Some(effective_concurrency),
                };

                let updated_node = match self
                    .store
                    .update_runner_node_runtime(node_id, &runtime_update)
                    .await
                {
                    Ok(n) => Some(n),
                    Err(e) => {
                        warn!(node_id = %node_id, error = %e, "failed persisting node Hello capabilities");
                        current_db
                    }
                };

                let node_name = updated_node
                    .as_ref()
                    .map(|n| n.name.clone())
                    .unwrap_or_else(|| node_id.to_string());
                let draining = updated_node.as_ref().is_some_and(|n| n.draining);

                {
                    let mut connected = self.connected.write().await;
                    if let Some(live) = connected.get_mut(&node_id) {
                        live.name = node_name.clone();
                        live.tags = merged_tags.clone();
                        live.executor = executor;
                        live.max_concurrency = effective_concurrency;
                        live.draining = draining;
                        live.container_cli = container_cli;
                        for jid in active_job_ids {
                            live.active_jobs.insert(jid);
                        }
                    }
                }

                let _ = out_tx
                    .send(ServerToNode::Welcome {
                        node_id,
                        node_name,
                        effective_tags: merged_tags,
                        max_concurrency: effective_concurrency,
                    })
                    .await;
                self.wait_notify.notify_waiters();
            }
            NodeToServer::Heartbeat { active_job_ids } => {
                let _ = self.store.touch_runner_node_heartbeat(node_id).await;
                {
                    let mut connected = self.connected.write().await;
                    if let Some(live) = connected.get_mut(&node_id) {
                        // Keep any reserved jobs that are provisioning alongside reported active jobs.
                        let reported: HashSet<Uuid> = active_job_ids.into_iter().collect();
                        if !reported.is_empty() {
                            for jid in reported {
                                live.active_jobs.insert(jid);
                            }
                        }
                    }
                }
            }
            NodeToServer::Pong => {
                let _ = self.store.touch_runner_node_heartbeat(node_id).await;
                debug!(node_id = %node_id, "received node Pong");
            }
            NodeToServer::ProvisionResult {
                req_id,
                ok,
                workspace_path,
                branch,
                is_worktree,
                note,
                error,
            } => {
                if let Some(tx) = self.pending_provision.write().await.remove(&req_id) {
                    if ok {
                        let path = PathBuf::from(workspace_path.unwrap_or_default());
                        let _ = tx.send(Ok(WorkspaceHandle {
                            job_id: Uuid::nil(), // populated by caller from spec.job_id if needed
                            path,
                            repo_root: None,
                            base_branch: None,
                            branch,
                            is_worktree,
                            note,
                        }));
                    } else {
                        let _ = tx.send(Err(
                            error.unwrap_or_else(|| "unknown node provisioning error".to_string()),
                        ));
                    }
                }
            }
            NodeToServer::JobOutput {
                job_id,
                stream,
                line,
            } => {
                let out_tx = {
                    let streams = self.active_streams.read().await;
                    streams.get(&job_id).map(|s| s.output_tx.clone())
                };
                if let Some(tx) = out_tx {
                    let _ = tx.send(OutputChunk { stream, line }).await;
                }
            }
            NodeToServer::JobExited {
                job_id,
                exit_code,
                error,
            } => {
                self.release_job_slot(job_id).await;
                if let Some(mut stream) = self.active_streams.write().await.remove(&job_id) {
                    if let Some(exit_tx) = stream.exit_tx.take() {
                        let res = match error {
                            Some(err) if !err.trim().is_empty() => Err(BurlError::Runner(err)),
                            _ => Ok(exit_code),
                        };
                        let _ = exit_tx.send(res);
                    }
                }
            }
            NodeToServer::ExecResult {
                req_id,
                ok,
                stdout_b64,
                stderr_b64,
                exit_code,
                error,
            } => {
                if let Some(tx) = self.pending_exec.write().await.remove(&req_id) {
                    if ok {
                        let stdout = BASE64.decode(stdout_b64).unwrap_or_default();
                        let stderr = BASE64.decode(stderr_b64).unwrap_or_default();
                        let _ = tx.send(Ok(ExecOutput {
                            stdout,
                            stderr,
                            exit_code,
                        }));
                    } else {
                        let _ = tx.send(Err(
                            error.unwrap_or_else(|| "remote exec failed".to_string()),
                        ));
                    }
                }
            }
            NodeToServer::ContainerExecResult {
                req_id,
                ok,
                result,
                error,
            } => {
                if let Some(tx) = self.pending_container_exec.write().await.remove(&req_id) {
                    match (ok, result) {
                        (true, Some(res)) => {
                            let _ = tx.send(Ok(res));
                        }
                        _ => {
                            let _ = tx.send(Err(error.unwrap_or_else(|| {
                                "remote container execution failed".to_string()
                            })));
                        }
                    }
                }
            }
            NodeToServer::SyncBundleResult { req_id, ok, error } => {
                if let Some(tx) = self.pending_sync_bundle.write().await.remove(&req_id) {
                    if ok {
                        let _ = tx.send(Ok(()));
                    } else {
                        let _ = tx.send(Err(
                            error.unwrap_or_else(|| "remote bundle sync failed".to_string()),
                        ));
                    }
                }
            }
            NodeToServer::PtyData {
                session_id,
                data_b64,
            } => {
                let pty_tx = {
                    let ptys = self.active_ptys.read().await;
                    ptys.get(&session_id).map(|p| p.output_tx.clone())
                };
                if let Some(tx) = pty_tx {
                    if let Ok(bytes) = BASE64.decode(data_b64) {
                        let _ = tx.send(bytes).await;
                    }
                }
            }
            NodeToServer::PtyClosed { session_id, .. } => {
                self.active_ptys.write().await.remove(&session_id);
            }
        }
    }
}

/// `JobRunner` wrapper that supports both pure remote-fleet mode (`--runner nodes`) and hybrid mode
/// (e.g. `--runner local|docker|podman` where tagged jobs dispatch to connected remote `burl node`s
/// while untagged jobs run locally).
pub struct HybridFleetRunner {
    fleet: Arc<NodeFleet>,
    fallback: Option<Arc<dyn JobRunner>>,
    fleet_only: bool,
}

impl HybridFleetRunner {
    pub fn new(
        fleet: Arc<NodeFleet>,
        fallback: Option<Arc<dyn JobRunner>>,
        fleet_only: bool,
    ) -> Arc<Self> {
        Arc::new(Self {
            fleet,
            fallback,
            fleet_only,
        })
    }

    async fn resolve_provision_routing(
        &self,
        job_id: Uuid,
    ) -> Result<(bool, Vec<String>, Option<String>, Option<Uuid>, Option<String>)> {
        let job = self.fleet.store.get_job(job_id).await?;
        let (tags, queue, user_id, fallback_name) = match job {
            Some(j) => (j.runner_tags, j.queue, j.created_by, j.created_by_name),
            None => (Vec::new(), None, None, None),
        };
        let recorded_username = self.fleet.job_owner_usernames.read().await.get(&job_id).cloned();
        let username = if let Some(uid) = user_id {
            // Fail closed on DB lookup error or missing user rather than falling back to
            // a mutable display name.
            self.fleet
                .store
                .get_user(uid)
                .await
                .ok()
                .flatten()
                .map(|u| u.username)
        } else {
            recorded_username.or(fallback_name)
        };
        let has_dedicated_queue = queue
            .as_deref()
            .and_then(normalize_queue_name)
            .is_some_and(|q| q != DEFAULT_QUEUE_NAME);
        let use_remote =
            self.fleet_only || self.fallback.is_none() || !tags.is_empty() || has_dedicated_queue;
        Ok((use_remote, tags, queue, user_id, username))
    }
}

#[async_trait]
impl JobRunner for HybridFleetRunner {
    async fn provision(&self, spec: &RunSpec) -> Result<WorkspaceHandle> {
        let (use_remote, required_tags, job_queue, owner_user_id, owner_username) =
            self.resolve_provision_routing(spec.job_id).await?;
        if !use_remote {
            let fb = self
                .fallback
                .as_ref()
                .ok_or_else(|| BurlError::Runner("no local fallback runner configured".into()))?;
            return fb.provision(spec).await;
        }

        let (node_id, node_name, node_executor, tx) = self
            .fleet
            .wait_and_reserve_node(
                spec.job_id,
                &required_tags,
                job_queue.as_deref(),
                owner_user_id,
                owner_username.as_deref(),
                Duration::from_secs(NODE_PROVISION_WAIT_SECS),
            )
            .await?;

        let _ = self
            .fleet
            .store
            .set_job_assigned_node(spec.job_id, Some(node_id), Some(&node_name))
            .await;

        let repo_str = spec.repo_path.display().to_string();
        let (repo_url, bundle_download_url, bundle_token) = if repos::is_remote_git_url(&repo_str) {
            (Some(repo_str.clone()), None, None)
        } else if Path::new(&repo_str).is_dir() {
            let url = format!(
                "{}/api/v1/nodes/jobs/{}/bundle",
                self.fleet.control_plane_url(),
                spec.job_id
            );
            let tok = self.fleet.settings().derive_job_bundle_token(spec.job_id);
            (None, Some(url), Some(tok))
        } else {
            (None, None, None)
        };

        let mut handle = self
            .fleet
            .provision_on_node(
                spec.job_id,
                node_id,
                &node_name,
                &node_executor,
                &tx,
                repo_url,
                repo_str,
                spec.base_branch.clone(),
                bundle_download_url,
                bundle_token,
            )
            .await?;
        handle.job_id = spec.job_id;
        handle.base_branch = spec.base_branch.clone();
        Ok(handle)
    }

    async fn start(&self, handle: &WorkspaceHandle, launch: LaunchSpec) -> Result<RunningProcess> {
        if self.fleet.is_job_assigned(handle.job_id).await || self.fleet_only {
            self.fleet.start_on_node(handle, launch).await
        } else if let Some(fb) = &self.fallback {
            fb.start(handle, launch).await
        } else {
            Err(BurlError::Runner(
                "job is not assigned to a compute node and no fallback runner is active".into(),
            ))
        }
    }

    async fn cancel(&self, job_id: Uuid) -> Result<()> {
        if self.fleet.is_job_assigned(job_id).await || self.fleet_only {
            self.fleet.cancel_on_node(job_id).await
        } else if let Some(fb) = &self.fallback {
            fb.cancel(job_id).await
        } else {
            Ok(())
        }
    }

    async fn reconcile(&self) -> Result<Vec<RecoveredJob>> {
        if let Some(fb) = &self.fallback {
            fb.reconcile().await
        } else {
            Ok(Vec::new())
        }
    }

    async fn cleanup(&self, handle: &WorkspaceHandle) -> Result<()> {
        if self.fleet.is_job_assigned(handle.job_id).await || self.fleet_only {
            self.fleet.cleanup_on_node(handle).await
        } else if let Some(fb) = &self.fallback {
            fb.cleanup(handle).await
        } else {
            Ok(())
        }
    }

    async fn attach_running(&self, job_id: Uuid) -> Result<Option<RunningProcess>> {
        if self.fleet.is_job_assigned(job_id).await || self.fleet_only {
            Ok(None)
        } else if let Some(fb) = &self.fallback {
            fb.attach_running(job_id).await
        } else {
            Ok(None)
        }
    }

    async fn open_terminal(
        &self,
        job_id: Uuid,
        cols: u16,
        rows: u16,
    ) -> Result<Option<RemoteTerminal>> {
        if self.fleet.is_job_assigned(job_id).await {
            self.fleet.open_terminal_on_node(job_id, cols, rows).await
        } else if let Some(fb) = &self.fallback {
            fb.open_terminal(job_id, cols, rows).await
        } else {
            Ok(None)
        }
    }

    async fn open_auth_terminal(&self, spec: AuthTerminalSpec) -> Result<Option<RemoteTerminal>> {
        if let Some(fb) = &self.fallback {
            fb.open_auth_terminal(spec).await
        } else {
            Ok(None)
        }
    }

    async fn exec_command(
        &self,
        job_id: Uuid,
        cmd: Vec<String>,
        stdin: Option<Vec<u8>>,
    ) -> Result<Option<ExecOutput>> {
        if self.fleet.is_job_assigned(job_id).await {
            self.fleet.exec_command_on_node(job_id, cmd, stdin).await
        } else if let Some(fb) = &self.fallback {
            fb.exec_command(job_id, cmd, stdin).await
        } else {
            Ok(None)
        }
    }

    async fn preview_endpoint(&self, job_id: Uuid) -> Result<PreviewEndpoint> {
        if self.fleet.is_job_assigned(job_id).await {
            Ok(PreviewEndpoint::Loopback)
        } else if let Some(fb) = &self.fallback {
            fb.preview_endpoint(job_id).await
        } else {
            Ok(PreviewEndpoint::Loopback)
        }
    }

    async fn active_pid(&self, job_id: Uuid) -> Option<u32> {
        if self.fleet.is_job_assigned(job_id).await {
            None
        } else if let Some(fb) = &self.fallback {
            fb.active_pid(job_id).await
        } else {
            None
        }
    }

    async fn run_ephemeral_container(&self, spec: ContainerExecSpec) -> Result<ContainerExecResult> {
        if self.fleet.is_job_assigned(spec.job_id).await || self.fleet_only {
            self.fleet.run_ephemeral_container_on_node(spec).await
        } else if let Some(fb) = &self.fallback {
            fb.run_ephemeral_container(spec).await
        } else {
            Err(BurlError::InvalidState(
                "ephemeral build/test container execution is not supported by the active runner"
                    .to_string(),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::SecretBox;

    async fn make_test_fleet() -> (Arc<NodeFleet>, PathBuf) {
        let dir = std::env::temp_dir().join(format!("burl-fleet-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = JobStore::connect_sqlite(&dir.join("burl.db")).await.unwrap();
        let redactor = Arc::new(SecretRedactor::new(Vec::new()));
        let secret_box = SecretBox::from_env_or_data_dir(None, &dir).unwrap();
        let settings = Arc::new(
            SettingsService::new(store.clone(), secret_box, Arc::clone(&redactor))
                .await
                .unwrap(),
        );
        let fleet = NodeFleet::new(
            store,
            settings,
            redactor,
            "http://127.0.0.1:3080".to_string(),
            dir.join("node-workspaces"),
        );
        (fleet, dir)
    }

    #[tokio::test]
    async fn schedules_least_loaded_node_respecting_tags_draining_and_pin() {
        let (fleet, dir) = make_test_fleet().await;
        let (tx_a, _rx_a) = mpsc::channel(16);
        let (tx_b, _rx_b) = mpsc::channel(16);
        let (tx_c, _rx_c) = mpsc::channel(16);

        let id_a = Uuid::new_v4();
        let id_b = Uuid::new_v4();
        let id_c = Uuid::new_v4();

        {
            let mut conn = fleet.connected.write().await;
            conn.insert(
                id_a,
                ConnectedNode {
                    node_id: id_a,
                    name: "gpu-01".into(),
                    tags: vec!["linux".into(), "gpu".into()],
                    assigned_queues: Vec::new(),
                    assigned_users: Vec::new(),
                    executor: "docker".into(),
                    max_concurrency: 2,
                    draining: false,
                    container_cli: Some("docker".into()),
                    tx: tx_a,
                    active_jobs: HashSet::from([Uuid::new_v4()]), // 1/2 busy
                    shutdown: CancellationToken::new(),
                },
            );
            conn.insert(
                id_b,
                ConnectedNode {
                    node_id: id_b,
                    name: "gpu-02".into(),
                    tags: vec!["linux".into(), "gpu".into()],
                    assigned_queues: Vec::new(),
                    assigned_users: Vec::new(),
                    executor: "docker".into(),
                    max_concurrency: 2,
                    draining: false,
                    container_cli: Some("docker".into()),
                    tx: tx_b,
                    active_jobs: HashSet::new(), // 0/2 idle
                    shutdown: CancellationToken::new(),
                },
            );
            conn.insert(
                id_c,
                ConnectedNode {
                    node_id: id_c,
                    name: "arm-01".into(),
                    tags: vec!["linux".into(), "arm64".into()],
                    assigned_queues: Vec::new(),
                    assigned_users: Vec::new(),
                    executor: "local".into(),
                    max_concurrency: 4,
                    draining: true, // draining!
                    container_cli: None,
                    tx: tx_c,
                    active_jobs: HashSet::new(),
                    shutdown: CancellationToken::new(),
                },
            );
        }

        // Least-loaded GPU node should pick gpu-02 (0/2 vs 1/2)
        let job1 = Uuid::new_v4();
        let (picked, name, _, _) = fleet
            .try_reserve_node(job1, &["gpu".into()], None, None, None)
            .await
            .expect("gpu node available");
        assert_eq!(picked, id_b);
        assert_eq!(name, "gpu-02");

        // Explicit pin `node:gpu-01` selects gpu-01 even though gpu-02 is also eligible
        let job2 = Uuid::new_v4();
        let (picked2, name2, _, _) = fleet
            .try_reserve_node(job2, &["node:gpu-01".into()], None, None, None)
            .await
            .expect("pinned node available");
        assert_eq!(picked2, id_a);
        assert_eq!(name2, "gpu-01");

        // Draining node arm-01 is excluded even when requested
        let job3 = Uuid::new_v4();
        assert!(fleet
            .try_reserve_node(job3, &["arm64".into()], None, None, None)
            .await
            .is_none());

        // Release slot on gpu-01 and verify it becomes available again
        fleet.release_job_slot(job2).await;
        let (picked4, _, _, _) = fleet
            .try_reserve_node(Uuid::new_v4(), &["node:gpu-01".into()], None, None, None)
            .await
            .expect("gpu-01 available after release");
        assert_eq!(picked4, id_a);

        // Dedicated queue + exclusive user assignment enforcement
        let alice_id = Uuid::new_v4();
        let bob_id = Uuid::new_v4();
        let id_priv = Uuid::new_v4();
        let (tx_priv, _rx_priv) = mpsc::channel(16);
        {
            let mut conn = fleet.connected.write().await;
            conn.insert(
                id_priv,
                ConnectedNode {
                    node_id: id_priv,
                    name: "alice-gpu".into(),
                    tags: vec!["linux".into(), "gpu".into()],
                    assigned_queues: vec!["gpu-private".into()],
                    assigned_users: vec![alice_id.to_string()],
                    executor: "local".into(),
                    max_concurrency: 2,
                    draining: false,
                    container_cli: None,
                    tx: tx_priv,
                    active_jobs: HashSet::new(),
                    shutdown: CancellationToken::new(),
                },
            );
        }

        // Bob cannot schedule on Alice's exclusive queue/node
        assert!(fleet
            .try_reserve_node(
                Uuid::new_v4(),
                &[],
                Some("gpu-private"),
                Some(bob_id),
                Some("bob"),
            )
            .await
            .is_none());

        // Alice can schedule on her exclusive queue/node
        let (picked_alice, picked_name, _, _) = fleet
            .try_reserve_node(
                Uuid::new_v4(),
                &[],
                Some("gpu-private"),
                Some(alice_id),
                Some("alice"),
            )
            .await
            .expect("Alice should be scheduled on her exclusive node");
        assert_eq!(picked_alice, id_priv);
        assert_eq!(picked_name, "alice-gpu");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
