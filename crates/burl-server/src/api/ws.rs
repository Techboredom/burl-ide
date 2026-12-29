use super::middleware::{
    actor_can_view_job, extract_client_ip, load_job_for_view, load_job_for_write,
};
use super::{ApiError, AppState};
use crate::auth::{record_control_audit, PresenceGuard, PresenceTracker};
use crate::manager::JobManager;
use crate::metrics::{Metrics, WsKind};
use crate::pty::PtySession;
use axum::extract::connect_info::ConnectInfo;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Extension, Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use burl_core::{
    ActorContext, DashboardEvent, Job, JobEvent, PresenceParticipant, RemoteTerminal,
};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::broadcast::error::RecvError;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Attachable Multi-Client PTY Terminal WebSocket
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub(super) struct TerminalQuery {
    #[serde(default = "default_cols")]
    cols: u16,
    #[serde(default = "default_rows")]
    rows: u16,
}

fn default_cols() -> u16 {
    100
}
fn default_rows() -> u16 {
    30
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum TerminalClientFrame {
    Input { data: String },
    Resize { cols: u16, rows: u16 },
}

pub(super) async fn terminal_ws(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(id): Path<Uuid>,
    Query(query): Query<TerminalQuery>,
) -> Result<Response, ApiError> {
    let job = load_job_for_write(&state, &actor, id).await?;
    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "terminal.attached",
        Some("job"),
        Some(&id.to_string()),
        format!("Attached interactive terminal to '{}'", job.title),
        serde_json::json!({}),
        ip,
    )
    .await;

    let (presence_guard, _presence_rx, _initial) = state.presence.join(id, &actor, "terminal");

    let backend = if let Some(remote) = state
        .manager
        .open_remote_terminal(id, query.cols, query.rows)
        .await?
    {
        TerminalBackend::Remote(remote)
    } else {
        let cwd = state.manager.resolve_job_workspace(id).await?;
        let session = if let Some((prog, args)) =
            state.manager.sandbox_wrap_shell_for_job(id, &cwd).await?
        {
            state
                .pty
                .get_or_spawn_command(id, &prog, &args, None, query.cols, query.rows)
                .await?
        } else {
            state
                .pty
                .get_or_spawn(id, cwd, query.cols, query.rows)
                .await?
        };
        TerminalBackend::Local(session)
    };
    let metrics = Arc::clone(&state.metrics);
    let shutdown = state.shutdown_token.clone();
    Ok(ws.on_upgrade(move |socket| {
        handle_terminal_socket(socket, backend, metrics, shutdown, presence_guard)
    }))
}

enum TerminalBackend {
    Local(Arc<PtySession>),
    Remote(RemoteTerminal),
}

enum TerminalOutputRx {
    Local(tokio::sync::broadcast::Receiver<Vec<u8>>),
    Remote(tokio::sync::mpsc::Receiver<Vec<u8>>),
}

impl TerminalOutputRx {
    async fn recv(&mut self) -> Option<Vec<u8>> {
        match self {
            TerminalOutputRx::Local(rx) => loop {
                match rx.recv().await {
                    Ok(bytes) => return Some(bytes),
                    Err(RecvError::Lagged(_)) => continue,
                    Err(RecvError::Closed) => return None,
                }
            },
            TerminalOutputRx::Remote(rx) => rx.recv().await,
        }
    }
}

async fn handle_terminal_socket(
    socket: WebSocket,
    backend: TerminalBackend,
    metrics: Arc<Metrics>,
    shutdown: CancellationToken,
    _presence_guard: PresenceGuard,
) {
    let _guard = metrics.track_ws(WsKind::Terminal);
    let (mut ws_tx, mut ws_rx) = socket.split();

    enum TerminalSink {
        Local(Arc<PtySession>),
        Remote {
            input_tx: tokio::sync::mpsc::Sender<Vec<u8>>,
            resize_tx: tokio::sync::mpsc::Sender<(u16, u16)>,
        },
    }

    let (scrollback, mut output_rx, sink) = match backend {
        TerminalBackend::Local(session) => {
            let (scrollback, live_rx) = session.attach();
            (
                scrollback,
                TerminalOutputRx::Local(live_rx),
                TerminalSink::Local(session),
            )
        }
        TerminalBackend::Remote(remote) => (
            Vec::new(),
            TerminalOutputRx::Remote(remote.output_rx),
            TerminalSink::Remote {
                input_tx: remote.input_tx,
                resize_tx: remote.resize_tx,
            },
        ),
    };

    if !scrollback.is_empty() {
        let frame =
            serde_json::json!({ "type": "output", "data": String::from_utf8_lossy(&scrollback) });
        if send_frame(&mut ws_tx, &frame).await.is_err() {
            return;
        }
    }

    loop {
        tokio::select! {
            _ = shutdown.cancelled() => {
                let _ = ws_tx.send(Message::Close(None)).await;
                break;
            }
            chunk = output_rx.recv() => {
                let Some(bytes) = chunk else { break };
                let frame = serde_json::json!({ "type": "output", "data": String::from_utf8_lossy(&bytes) });
                if send_frame(&mut ws_tx, &frame).await.is_err() {
                    break;
                }
            }
            incoming = ws_rx.next() => {
                match incoming {
                    Some(Ok(Message::Text(raw))) => {
                        if let Ok(frame) = serde_json::from_str::<TerminalClientFrame>(&raw) {
                            match frame {
                                TerminalClientFrame::Input { data } => match &sink {
                                    TerminalSink::Local(s) => {
                                        if s.write_input(data.as_bytes()).is_err() {
                                            break;
                                        }
                                    }
                                    TerminalSink::Remote { input_tx, .. } => {
                                        if input_tx.send(data.into_bytes()).await.is_err() {
                                            break;
                                        }
                                    }
                                },
                                TerminalClientFrame::Resize { cols, rows } => match &sink {
                                    TerminalSink::Local(s) => s.resize(cols, rows),
                                    TerminalSink::Remote { resize_tx, .. } => {
                                        let _ = resize_tx.send((cols, rows)).await;
                                    }
                                },
                            }
                        }
                    }
                    Some(Ok(Message::Binary(bytes))) => match &sink {
                        TerminalSink::Local(s) => {
                            if s.write_input(&bytes).is_err() {
                                break;
                            }
                        }
                        TerminalSink::Remote { input_tx, .. } => {
                            if input_tx.send(bytes.to_vec()).await.is_err() {
                                break;
                            }
                        }
                    },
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
}

// ---------------------------------------------------------------------------
// Event Streaming Endpoints
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub(super) struct EventsQuery {
    #[serde(default)]
    after_seq: u64,
    #[serde(default = "default_limit")]
    limit: u32,
}

fn default_limit() -> u32 {
    500
}

pub(super) async fn list_job_events(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
    Query(query): Query<EventsQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let _ = load_job_for_view(&state, &actor, id).await?;

    let limit = query.limit.clamp(1, 2000);
    let events = state
        .manager
        .store()
        .list_events_after(id, query.after_seq, limit)
        .await?;
    Ok(Json(serde_json::json!({ "events": events })))
}

#[derive(Deserialize)]
pub(super) struct StreamQuery {
    #[serde(default)]
    after_seq: u64,
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum JobStreamFrame {
    Event {
        event: JobEvent,
    },
    ReplayComplete {
        last_seq: u64,
    },
    Presence {
        participants: Vec<PresenceParticipant>,
    },
}

pub(super) async fn job_stream_ws(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
    Query(query): Query<StreamQuery>,
) -> Result<Response, ApiError> {
    let _ = load_job_for_view(&state, &actor, id).await?;

    let after_seq = query.after_seq;
    let metrics = Arc::clone(&state.metrics);
    let shutdown = state.shutdown_token.clone();
    let presence = state.presence.clone();
    Ok(ws.on_upgrade(move |socket| {
        handle_job_socket(
            socket,
            state.manager,
            id,
            after_seq,
            metrics,
            shutdown,
            presence,
            actor,
        )
    }))
}

async fn backfill_events_from_store(
    manager: &JobManager,
    job_id: Uuid,
    last_sent_seq: &mut u64,
    ws_tx: &mut futures_util::stream::SplitSink<WebSocket, Message>,
) -> Result<(), ()> {
    const BATCH_SIZE: u32 = 500;
    loop {
        let batch = manager
            .store()
            .list_events_after(job_id, *last_sent_seq, BATCH_SIZE)
            .await
            .map_err(|e| {
                warn!(job_id = %job_id, error = %e, "event backfill query failed");
            })?;

        let count = batch.len();
        for ev in batch {
            *last_sent_seq = ev.seq;
            send_frame(ws_tx, &JobStreamFrame::Event { event: ev }).await?;
        }
        if (count as u32) < BATCH_SIZE {
            break;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn handle_job_socket(
    socket: WebSocket,
    manager: Arc<JobManager>,
    job_id: Uuid,
    after_seq: u64,
    metrics: Arc<Metrics>,
    shutdown: CancellationToken,
    presence: PresenceTracker,
    actor: ActorContext,
) {
    let _guard = metrics.track_ws(WsKind::Job);
    let (_presence_guard, mut presence_rx, initial_participants) =
        presence.join(job_id, &actor, "stream");
    let (mut ws_tx, mut ws_rx) = socket.split();

    let mut live_rx = manager.subscribe_job(job_id).await;
    let mut last_sent_seq = after_seq;

    if backfill_events_from_store(&manager, job_id, &mut last_sent_seq, &mut ws_tx)
        .await
        .is_err()
    {
        return;
    }

    if send_frame(
        &mut ws_tx,
        &JobStreamFrame::ReplayComplete {
            last_seq: last_sent_seq,
        },
    )
    .await
    .is_err()
    {
        return;
    }

    if send_frame(
        &mut ws_tx,
        &JobStreamFrame::Presence {
            participants: initial_participants,
        },
    )
    .await
    .is_err()
    {
        return;
    }

    loop {
        tokio::select! {
            _ = shutdown.cancelled() => {
                let _ = ws_tx.send(Message::Close(None)).await;
                break;
            }
            p = presence_rx.recv() => {
                match p {
                    Ok(participants) => {
                        if send_frame(&mut ws_tx, &JobStreamFrame::Presence { participants }).await.is_err() {
                            break;
                        }
                    }
                    Err(RecvError::Lagged(_)) => {
                        let participants = presence.list(job_id);
                        if send_frame(&mut ws_tx, &JobStreamFrame::Presence { participants }).await.is_err() {
                            break;
                        }
                    }
                    Err(RecvError::Closed) => {}
                }
            }
            recv = live_rx.recv() => {
                match recv {
                    Ok(ev) => {
                        if ev.seq <= last_sent_seq {
                            continue;
                        }
                        if ev.seq > last_sent_seq + 1 {
                            debug!(
                                job_id = %job_id,
                                expected = last_sent_seq + 1,
                                received = ev.seq,
                                "detected sequence gap in live stream; backfilling from store"
                            );
                            if backfill_events_from_store(&manager, job_id, &mut last_sent_seq, &mut ws_tx).await.is_err() {
                                break;
                            }
                            if ev.seq <= last_sent_seq {
                                continue;
                            }
                        }
                        last_sent_seq = ev.seq;
                        if send_frame(&mut ws_tx, &JobStreamFrame::Event { event: ev }).await.is_err() {
                            break;
                        }
                    }
                    Err(RecvError::Lagged(skipped)) => {
                        debug!(job_id = %job_id, skipped = skipped, "live ws lagged; catching up from store");
                        if backfill_events_from_store(&manager, job_id, &mut last_sent_seq, &mut ws_tx).await.is_err() {
                            break;
                        }
                    }
                    Err(RecvError::Closed) => break,
                }
            }
            incoming = ws_rx.next() => {
                match incoming {
                    Some(Ok(Message::Ping(payload))) => {
                        if ws_tx.send(Message::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Err(_)) => break,
                    _ => {}
                }
            }
        }
    }
}

async fn send_frame<T: Serialize>(
    ws_tx: &mut futures_util::stream::SplitSink<WebSocket, Message>,
    frame: &T,
) -> Result<(), ()> {
    let text = serde_json::to_string(frame).map_err(|_| ())?;
    ws_tx.send(Message::Text(text.into())).await.map_err(|_| ())
}

pub(super) async fn dashboard_stream_ws(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
) -> Response {
    let metrics = Arc::clone(&state.metrics);
    let shutdown = state.shutdown_token.clone();
    ws.on_upgrade(move |socket| {
        handle_dashboard_socket(socket, state.manager, metrics, shutdown, actor)
    })
}

async fn handle_dashboard_socket(
    socket: WebSocket,
    manager: Arc<JobManager>,
    metrics: Arc<Metrics>,
    shutdown: CancellationToken,
    actor: ActorContext,
) {
    let _guard = metrics.track_ws(WsKind::Dashboard);
    let (mut ws_tx, mut ws_rx) = socket.split();
    let mut rx = manager.subscribe_dashboard();
    let mut visible_job_ids: HashSet<Uuid> = HashSet::new();

    if let Ok(all_jobs) = manager.store().list_jobs().await {
        let jobs: Vec<Job> = all_jobs
            .into_iter()
            .filter(|j| actor_can_view_job(&actor, j))
            .collect();
        visible_job_ids.extend(jobs.iter().map(|j| j.id));
        let snapshot = serde_json::json!({
            "kind": "snapshot",
            "jobs": jobs,
        });
        if send_frame(&mut ws_tx, &snapshot).await.is_err() {
            return;
        }
    }

    loop {
        tokio::select! {
            _ = shutdown.cancelled() => {
                let _ = ws_tx.send(Message::Close(None)).await;
                break;
            }
            recv = rx.recv() => {
                match recv {
                    Ok(ev) => {
                        let visible = match &ev {
                            DashboardEvent::JobCreated { job }
                            | DashboardEvent::JobUpdated { job } => {
                                if actor_can_view_job(&actor, job) {
                                    visible_job_ids.insert(job.id);
                                    true
                                } else {
                                    visible_job_ids.remove(&job.id);
                                    false
                                }
                            }
                            DashboardEvent::JobDeleted { job_id } => {
                                visible_job_ids.remove(job_id)
                            }
                        };
                        if visible && send_frame(&mut ws_tx, &ev).await.is_err() {
                            break;
                        }
                    }
                    Err(RecvError::Lagged(_)) => {
                        if let Ok(all_jobs) = manager.store().list_jobs().await {
                            let jobs: Vec<Job> = all_jobs
                                .into_iter()
                                .filter(|j| actor_can_view_job(&actor, j))
                                .collect();
                            visible_job_ids.clear();
                            visible_job_ids.extend(jobs.iter().map(|j| j.id));
                            let snapshot = serde_json::json!({
                                "kind": "snapshot",
                                "jobs": jobs,
                            });
                            if send_frame(&mut ws_tx, &snapshot).await.is_err() {
                                break;
                            }
                        }
                    }
                    Err(RecvError::Closed) => break,
                }
            }
            incoming = ws_rx.next() => {
                match incoming {
                    Some(Ok(Message::Ping(payload))) => {
                        if ws_tx.send(Message::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Err(_)) => break,
                    _ => {}
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Headless Native Worker WebSocket Bridge (Phase 11A)
// ---------------------------------------------------------------------------

pub(super) async fn worker_bridge_ws(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    ws: std::result::Result<
        WebSocketUpgrade,
        axum::extract::ws::rejection::WebSocketUpgradeRejection,
    >,
) -> Response {
    // Validate the WebSocket upgrade BEFORE consuming the single-use worker token so
    // non-WS HTTP probes cannot burn an active job's bridge credential.
    let Ok(ws) = ws else {
        return (
            StatusCode::UPGRADE_REQUIRED,
            Json(serde_json::json!({ "error": "WebSocket upgrade required" })),
        )
            .into_response();
    };

    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::trim)
        .unwrap_or("");
    if token.is_empty() {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "missing worker bearer token" })),
        )
            .into_response();
    }

    let attached = match state.manager.attach_worker_bridge(id, token).await {
        Ok(a) => a,
        Err(e) => {
            return (
                StatusCode::UNAUTHORIZED,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
                .into_response();
        }
    };

    ws.on_upgrade(move |socket| handle_worker_bridge_socket(id, socket, attached))
}

#[derive(Debug, Deserialize)]
pub(super) struct WorkerContainerExecRequest {
    image: String,
    command: String,
    #[serde(default)]
    workdir: Option<String>,
    #[serde(default)]
    env: std::collections::HashMap<String, String>,
    #[serde(default)]
    timeout_secs: Option<u64>,
    #[serde(default)]
    cpu_limit: Option<String>,
    #[serde(default)]
    memory_limit: Option<String>,
}

/// Spawns an ephemeral build/test container/Pod mounted on the active job's `/workspace`.
/// Authenticated strictly by the job-scoped HMAC token (`BURL_JOB_EXEC_TOKEN`).
pub(super) async fn worker_container_exec(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    Json(req): Json<WorkerContainerExecRequest>,
) -> Result<Json<burl_core::ContainerExecResult>, ApiError> {
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::trim)
        .unwrap_or("");
    if token.is_empty() {
        return Err(ApiError(burl_core::BurlError::Unauthorized(
            "missing job container-exec bearer token".to_string(),
        )));
    }

    let result = state
        .manager
        .execute_ephemeral_container_for_job(
            id,
            token,
            &req.image,
            &req.command,
            req.workdir,
            req.env,
            req.timeout_secs,
            req.cpu_limit,
            req.memory_limit,
        )
        .await?;

    Ok(Json(result))
}

/// Spawns a follow-up or parallel child job on behalf of an active parent job.
/// Authenticated strictly by the job-scoped HMAC token (`BURL_JOB_SPAWN_TOKEN`).
pub(super) async fn worker_spawn_job(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    Json(req): Json<burl_core::SpawnChildJobRequest>,
) -> Result<Json<burl_core::SpawnChildJobResponse>, ApiError> {
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::trim)
        .unwrap_or("");
    if token.is_empty() {
        return Err(ApiError(burl_core::BurlError::Unauthorized(
            "missing job spawn bearer token".to_string(),
        )));
    }

    let result = state
        .manager
        .spawn_child_job_for_job(id, token, req)
        .await?;

    Ok(Json(result))
}

fn extract_bearer_token<'a>(headers: &'a HeaderMap, missing_msg: &str) -> Result<&'a str, ApiError> {
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::trim)
        .unwrap_or("");
    if token.is_empty() {
        return Err(ApiError(burl_core::BurlError::Unauthorized(
            missing_msg.to_string(),
        )));
    }
    Ok(token)
}

#[derive(Deserialize)]
pub(super) struct SlurmStatusQuery {
    #[serde(default)]
    wait_secs: u64,
}

#[derive(Deserialize)]
pub(super) struct SlurmLogsQuery {
    #[serde(default)]
    tail_lines: Option<usize>,
}

pub(super) async fn worker_slurm_submit(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    Json(req): Json<burl_core::SlurmSubmitRequest>,
) -> Result<Json<burl_core::SlurmSubmittedJobInfo>, ApiError> {
    let token = extract_bearer_token(&headers, "missing job SLURM bearer token")?;
    let info = state.manager.slurm_submit_for_job(id, token, req).await?;
    Ok(Json(info))
}

pub(super) async fn worker_slurm_list(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    let token = extract_bearer_token(&headers, "missing job SLURM bearer token")?;
    let jobs = state.manager.slurm_list_for_job(id, token).await?;
    Ok(Json(serde_json::json!({ "jobs": jobs })))
}

pub(super) async fn worker_slurm_status(
    State(state): State<AppState>,
    Path((id, slurm_job_id)): Path<(Uuid, String)>,
    Query(query): Query<SlurmStatusQuery>,
    headers: HeaderMap,
) -> Result<Json<burl_core::SlurmSubmittedJobInfo>, ApiError> {
    let token = extract_bearer_token(&headers, "missing job SLURM bearer token")?;
    let info = state
        .manager
        .slurm_status_for_job(id, token, &slurm_job_id, query.wait_secs)
        .await?;
    Ok(Json(info))
}

pub(super) async fn worker_slurm_logs(
    State(state): State<AppState>,
    Path((id, slurm_job_id)): Path<(Uuid, String)>,
    Query(query): Query<SlurmLogsQuery>,
    headers: HeaderMap,
) -> Result<Json<burl_core::SlurmJobLogsResponse>, ApiError> {
    let token = extract_bearer_token(&headers, "missing job SLURM bearer token")?;
    let res = state
        .manager
        .slurm_logs_for_job(id, token, &slurm_job_id, query.tail_lines)
        .await?;
    Ok(Json(res))
}

pub(super) async fn worker_slurm_cancel(
    State(state): State<AppState>,
    Path((id, slurm_job_id)): Path<(Uuid, String)>,
    headers: HeaderMap,
) -> Result<Json<burl_core::SlurmSubmittedJobInfo>, ApiError> {
    let token = extract_bearer_token(&headers, "missing job SLURM bearer token")?;
    let info = state
        .manager
        .slurm_cancel_for_job(id, token, &slurm_job_id)
        .await?;
    Ok(Json(info))
}

async fn handle_worker_bridge_socket(
    job_id: Uuid,
    socket: WebSocket,
    attached: crate::manager::WorkerBridgeAttached,
) {
    use burl_agent::control::ApprovalRequest;
    use burl_agent::worker_protocol::{ServerToWorker, WorkerToServer};

    let crate::manager::WorkerBridgeAttached {
        init,
        update_tx,
        approval_tx,
        mut server_cmd_rx,
        finished_tx,
    } = attached;

    let (mut ws_tx, mut ws_rx) = socket.split();
    let (outbound_tx, mut outbound_rx) = tokio::sync::mpsc::channel::<ServerToWorker>(64);
    let approval_waiter_sem = Arc::new(tokio::sync::Semaphore::new(16));

    let mut init_pending = Some(init);
    let mut finished_tx = Some(finished_tx);
    let mut ping_interval = tokio::time::interval(Duration::from_secs(25));
    ping_interval.tick().await;

    loop {
        tokio::select! {
            _ = ping_interval.tick() => {
                if send_frame(&mut ws_tx, &ServerToWorker::Ping).await.is_err() {
                    break;
                }
            }
            cmd = server_cmd_rx.recv() => {
                if let Some(frame) = cmd {
                    if send_frame(&mut ws_tx, &frame).await.is_err() {
                        break;
                    }
                }
            }
            out = outbound_rx.recv() => {
                if let Some(frame) = out {
                    if send_frame(&mut ws_tx, &frame).await.is_err() {
                        break;
                    }
                }
            }
            incoming = ws_rx.next() => {
                match incoming {
                    Some(Ok(Message::Text(txt))) => {
                        match serde_json::from_str::<WorkerToServer>(&txt) {
                            Ok(WorkerToServer::Ready { hostname, workspace_dir }) => {
                                debug!(job_id = %job_id, hostname = %hostname, workspace = %workspace_dir, "headless worker connected");
                                if let Some(init_frame) = init_pending.take() {
                                    if send_frame(&mut ws_tx, &init_frame).await.is_err() {
                                        break;
                                    }
                                }
                            }
                            Ok(WorkerToServer::Update { update }) => {
                                let _ = update_tx.send(update).await;
                            }
                            Ok(WorkerToServer::ApprovalRequest { request_id, tool, title, input }) => {
                                let Ok(permit) = Arc::clone(&approval_waiter_sem).try_acquire_owned() else {
                                    warn!(job_id = %job_id, request_id = %request_id, "too many concurrent approval requests from worker; rejecting");
                                    let _ = outbound_tx.try_send(ServerToWorker::ApprovalDecision {
                                        request_id,
                                        approved: false,
                                        note: Some("too many pending approval requests".to_string()),
                                    });
                                    continue;
                                };
                                let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
                                let req = ApprovalRequest {
                                    request_id: request_id.clone(),
                                    tool,
                                    title,
                                    input,
                                    reply_tx,
                                };
                                if approval_tx.send(req).await.is_ok() {
                                    let out_tx = outbound_tx.clone();
                                    tokio::spawn(async move {
                                        let _permit = permit;
                                        if let Ok(decision) = reply_rx.await {
                                            let _ = out_tx
                                                .send(ServerToWorker::ApprovalDecision {
                                                    request_id,
                                                    approved: decision.approved,
                                                    note: decision.note,
                                                })
                                                .await;
                                        }
                                    });
                                }
                            }
                            Ok(WorkerToServer::Finished { ok, error }) => {
                                if let Some(tx) = finished_tx.take() {
                                    let res = if ok {
                                        Ok(())
                                    } else {
                                        Err(error.unwrap_or_else(|| "worker reported failure".to_string()))
                                    };
                                    let _ = tx.send(res);
                                }
                                break;
                            }
                            Ok(WorkerToServer::Pong) => {}
                            Err(e) => {
                                warn!(job_id = %job_id, error = %e, "invalid WorkerToServer message");
                            }
                        }
                    }
                    Some(Ok(Message::Ping(p))) => {
                        let _ = ws_tx.send(Message::Pong(p)).await;
                    }
                    Some(Ok(Message::Close(_))) | None => {
                        break;
                    }
                    Some(Err(e)) => {
                        warn!(job_id = %job_id, error = %e, "worker bridge websocket error");
                        break;
                    }
                    _ => {}
                }
            }
        }
    }

    // If worker disconnected without sending Finished, report clean error so JobManager doesn't hang.
    if let Some(tx) = finished_tx.take() {
        let _ = tx.send(Err("worker bridge disconnected before completion".to_string()));
    }
    let _ = ws_tx.send(Message::Close(None)).await;
}
