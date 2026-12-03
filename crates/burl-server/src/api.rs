use crate::manager::JobManager;
use crate::pty::{PtyManager, PtySession};
use crate::workspace::{self, GitCommitRequest, GitCreatePrRequest, WriteFileRequest};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, Request, State};
use axum::http::{header, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use burl_core::{
    ApprovalDecisionRequest, BurlError, CreateJobRequest, JobEvent, NoticeLevel, ResumeJobRequest,
    SteerJobRequest,
};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio::sync::broadcast::error::RecvError;
use tracing::{debug, warn};
use uuid::Uuid;

#[derive(Clone)]
pub struct AppState {
    pub manager: Arc<JobManager>,
    pub pty: Arc<PtyManager>,
    pub auth_token: Option<String>,
    pub trusted_auth_header: Option<String>,
}

pub fn router(state: AppState) -> Router {
    let protected = Router::new()
        .route("/info", get(server_info))
        .route("/notifications/test", post(test_notifications))
        .route("/agents", get(list_agents))
        .route("/jobs", get(list_jobs).post(create_job))
        .route("/jobs/{id}", get(get_job).delete(delete_job))
        .route("/jobs/{id}/cancel", post(cancel_job))
        .route("/jobs/{id}/retry", post(retry_job))
        .route("/jobs/{id}/resume", post(resume_job))
        .route("/jobs/{id}/pause", post(pause_job))
        .route("/jobs/{id}/unpause", post(unpause_job))
        .route("/jobs/{id}/steer", post(steer_job))
        .route("/jobs/{id}/approvals/{request_id}", post(resolve_approval))
        .route("/jobs/{id}/events", get(list_job_events))
        .route("/jobs/{id}/stream", get(job_stream_ws))
        .route("/jobs/{id}/files", get(list_files))
        .route("/jobs/{id}/files/index", get(list_file_index))
        .route("/jobs/{id}/file", get(read_file).put(write_file))
        .route("/jobs/{id}/git/status", get(git_status))
        .route("/jobs/{id}/git/diff", get(git_diff))
        .route("/jobs/{id}/git/commit", post(git_commit))
        .route("/jobs/{id}/git/push", post(git_push))
        .route("/jobs/{id}/git/pr", post(git_create_pr))
        .route("/jobs/{id}/terminal", get(terminal_ws))
        .route("/stream", get(dashboard_stream_ws))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            auth_middleware,
        ));

    Router::new()
        .route("/health", get(health))
        .merge(protected)
        .with_state(state)
}

async fn auth_middleware(State(state): State<AppState>, req: Request, next: Next) -> Response {
    if state.auth_token.is_none() && state.trusted_auth_header.is_none() {
        return next.run(req).await;
    }

    if let Some(trusted_header) = state.trusted_auth_header.as_deref() {
        let trusted_ok = req
            .headers()
            .get(trusted_header)
            .and_then(|v| v.to_str().ok())
            .map(|v| !v.trim().is_empty())
            .unwrap_or(false);
        if trusted_ok {
            return next.run(req).await;
        }
    }

    if let Some(expected) = state.auth_token.as_deref() {
        let header_ok = req
            .headers()
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .map(|tok| tok == expected)
            .unwrap_or(false);

        if header_ok {
            return next.run(req).await;
        }

        let query_ok = req
            .uri()
            .query()
            .map(|q| {
                q.split('&').any(|pair| {
                    pair.split_once('=')
                        .map(|(k, v)| k == "token" && v == expected)
                        .unwrap_or(false)
                })
            })
            .unwrap_or(false);

        if query_ok {
            return next.run(req).await;
        }
    }

    (
        StatusCode::UNAUTHORIZED,
        Json(serde_json::json!({ "error": "unauthorized" })),
    )
        .into_response()
}

#[derive(Serialize)]
struct HealthResponse {
    status: &'static str,
    version: &'static str,
    auth_required: bool,
}

async fn health(State(state): State<AppState>) -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "ok",
        version: env!("CARGO_PKG_VERSION"),
        auth_required: state.auth_token.is_some() || state.trusted_auth_header.is_some(),
    })
}

#[derive(Serialize)]
struct ServerInfoResponse {
    version: &'static str,
    default_repo_path: String,
    runner: &'static str,
    store: &'static str,
    notifications_enabled: bool,
    max_concurrent_jobs: usize,
    default_max_turns: Option<u32>,
    default_max_cost_usd: Option<f64>,
}

async fn server_info(State(state): State<AppState>) -> Json<ServerInfoResponse> {
    Json(ServerInfoResponse {
        version: env!("CARGO_PKG_VERSION"),
        default_repo_path: state.manager.default_repo_path().display().to_string(),
        runner: state.manager.runner_name(),
        store: state.manager.store().backend_name(),
        notifications_enabled: state.manager.notifier().is_enabled(),
        max_concurrent_jobs: state.manager.max_concurrent_jobs(),
        default_max_turns: state.manager.default_max_turns(),
        default_max_cost_usd: state.manager.default_max_cost_usd(),
    })
}

async fn test_notifications(
    State(state): State<AppState>,
) -> Result<Json<serde_json::Value>, ApiError> {
    match state.manager.notifier().send_test_ping().await {
        Ok(channels) => Ok(Json(serde_json::json!({
            "ok": true,
            "delivered": channels,
        }))),
        Err(msg) => Err(ApiError(BurlError::InvalidRequest(msg))),
    }
}

async fn list_agents() -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "agents": burl_agent::list_presets(),
    }))
}

async fn list_jobs(State(state): State<AppState>) -> Result<Json<serde_json::Value>, ApiError> {
    let jobs = state.manager.store().list_jobs().await?;
    Ok(Json(serde_json::json!({ "jobs": jobs })))
}

async fn create_job(
    State(state): State<AppState>,
    Json(req): Json<CreateJobRequest>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let job = state.manager.create_and_start_job(req).await?;
    Ok((StatusCode::CREATED, Json(serde_json::json!({ "job": job }))))
}

async fn get_job(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let job = state
        .manager
        .store()
        .get_job(id)
        .await?
        .ok_or(BurlError::JobNotFound(id))?;
    Ok(Json(serde_json::json!({ "job": job })))
}

async fn cancel_job(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let job = state.manager.cancel_job(id).await?;
    Ok(Json(serde_json::json!({ "job": job })))
}

async fn retry_job(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let job = state.manager.retry_job(id).await?;
    Ok((StatusCode::CREATED, Json(serde_json::json!({ "job": job }))))
}

async fn resume_job(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Option<Json<ResumeJobRequest>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let body = req
        .map(|Json(r)| r)
        .unwrap_or(ResumeJobRequest { prompt: None });
    let job = state.manager.resume_job(id, body).await?;
    Ok(Json(serde_json::json!({ "job": job })))
}

async fn pause_job(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let job = state.manager.pause_job(id).await?;
    Ok(Json(serde_json::json!({ "job": job })))
}

async fn unpause_job(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let job = state.manager.unpause_job(id).await?;
    Ok(Json(serde_json::json!({ "job": job })))
}

async fn steer_job(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<SteerJobRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let job = state.manager.steer_job(id, req).await?;
    Ok(Json(serde_json::json!({ "job": job })))
}

async fn resolve_approval(
    State(state): State<AppState>,
    Path((id, request_id)): Path<(Uuid, String)>,
    Json(req): Json<ApprovalDecisionRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let job = state.manager.resolve_approval(id, request_id, req).await?;
    Ok(Json(serde_json::json!({ "job": job })))
}

async fn delete_job(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    state.manager.delete_job(id).await?;
    Ok(StatusCode::NO_CONTENT)
}

// --- Workspace Files & Git Endpoints ---

#[derive(Deserialize)]
struct PathQuery {
    #[serde(default)]
    path: String,
}

async fn list_files(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Query(query): Query<PathQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let ws = state.manager.resolve_job_workspace(id).await?;
    let entries = workspace::list_directory(&ws, &query.path)?;
    Ok(Json(serde_json::json!({
        "path": if query.path.trim().is_empty() { "." } else { query.path.trim() },
        "entries": entries,
    })))
}

async fn list_file_index(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let ws = state.manager.resolve_job_workspace(id).await?;
    let files = tokio::task::spawn_blocking(move || workspace::list_file_index(&ws))
        .await
        .map_err(|e| BurlError::Runner(format!("file index task failed: {e}")))??;
    Ok(Json(serde_json::json!({ "files": files })))
}

async fn read_file(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Query(query): Query<PathQuery>,
) -> Result<Json<workspace::FileContentResponse>, ApiError> {
    let ws = state.manager.resolve_job_workspace(id).await?;
    let res = workspace::read_workspace_file(&ws, &query.path)?;
    Ok(Json(res))
}

async fn write_file(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<WriteFileRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let ws = state.manager.resolve_job_workspace(id).await?;
    workspace::write_workspace_file(&ws, &req)?;
    Ok(Json(serde_json::json!({ "ok": true, "path": req.path })))
}

async fn git_status(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<workspace::GitStatusResponse>, ApiError> {
    let ws = state.manager.resolve_job_workspace(id).await?;
    let status = workspace::git_status(&ws).await?;
    Ok(Json(status))
}

#[derive(Deserialize)]
struct OptionalPathQuery {
    path: Option<String>,
}

async fn git_diff(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Query(query): Query<OptionalPathQuery>,
) -> Result<Json<workspace::GitDiffResponse>, ApiError> {
    let ws = state.manager.resolve_job_workspace(id).await?;
    let diff = workspace::git_diff(&ws, query.path.as_deref()).await?;
    Ok(Json(diff))
}

async fn git_commit(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<GitCommitRequest>,
) -> Result<Json<workspace::GitActionResponse>, ApiError> {
    let ws = state.manager.resolve_job_workspace(id).await?;
    let res = workspace::git_commit(&ws, &req).await?;
    state
        .manager
        .emit_notice(
            id,
            NoticeLevel::Info,
            format!("Git commit: {}", req.message.trim()),
        )
        .await;
    Ok(Json(res))
}

async fn git_push(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<workspace::GitActionResponse>, ApiError> {
    let ws = state.manager.resolve_job_workspace(id).await?;
    let res = workspace::git_push(&ws).await?;
    state
        .manager
        .emit_notice(
            id,
            NoticeLevel::Info,
            format!("Git push succeeded: {}", res.output),
        )
        .await;
    Ok(Json(res))
}

async fn git_create_pr(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<GitCreatePrRequest>,
) -> Result<Json<workspace::GitCreatePrResponse>, ApiError> {
    let ws = state.manager.resolve_job_workspace(id).await?;
    let res = workspace::git_create_pr(&ws, &req).await?;
    state
        .manager
        .emit_notice(
            id,
            NoticeLevel::Info,
            match &res.url {
                Some(url) => format!("Pull request created: {url}"),
                None => format!("Pull request created: {}", req.title.trim()),
            },
        )
        .await;
    Ok(Json(res))
}

// --- Attachable Multi-Client PTY Terminal WebSocket ---

#[derive(Deserialize)]
struct TerminalQuery {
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

async fn terminal_ws(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Query(query): Query<TerminalQuery>,
) -> Result<Response, ApiError> {
    let cwd = state.manager.resolve_job_workspace(id).await?;
    let session = state
        .pty
        .get_or_spawn(id, cwd, query.cols, query.rows)
        .await?;
    Ok(ws.on_upgrade(move |socket| handle_terminal_socket(socket, session)))
}

async fn handle_terminal_socket(socket: WebSocket, session: Arc<PtySession>) {
    let (mut ws_tx, mut ws_rx) = socket.split();
    let (scrollback, mut live_rx) = session.attach();

    if !scrollback.is_empty() {
        let text = String::from_utf8_lossy(&scrollback).into_owned();
        let frame = serde_json::json!({ "type": "output", "data": text });
        if send_frame(&mut ws_tx, &frame).await.is_err() {
            return;
        }
    }

    loop {
        tokio::select! {
            chunk = live_rx.recv() => {
                match chunk {
                    Ok(bytes) => {
                        let text = String::from_utf8_lossy(&bytes).into_owned();
                        let frame = serde_json::json!({ "type": "output", "data": text });
                        if send_frame(&mut ws_tx, &frame).await.is_err() {
                            break;
                        }
                    }
                    Err(RecvError::Lagged(_)) => continue,
                    Err(RecvError::Closed) => break,
                }
            }
            incoming = ws_rx.next() => {
                match incoming {
                    Some(Ok(Message::Text(raw))) => {
                        if let Ok(frame) = serde_json::from_str::<TerminalClientFrame>(&raw) {
                            match frame {
                                TerminalClientFrame::Input { data } => {
                                    if session.write_input(data.as_bytes()).is_err() {
                                        break;
                                    }
                                }
                                TerminalClientFrame::Resize { cols, rows } => {
                                    session.resize(cols, rows);
                                }
                            }
                        }
                    }
                    Some(Ok(Message::Binary(bytes))) => {
                        if session.write_input(&bytes).is_err() {
                            break;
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
}

// --- Event Streaming Endpoints ---

#[derive(Deserialize)]
struct EventsQuery {
    #[serde(default)]
    after_seq: u64,
    #[serde(default = "default_limit")]
    limit: u32,
}

fn default_limit() -> u32 {
    500
}

async fn list_job_events(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Query(query): Query<EventsQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let _ = state
        .manager
        .store()
        .get_job(id)
        .await?
        .ok_or(BurlError::JobNotFound(id))?;

    let limit = query.limit.clamp(1, 2000);
    let events = state
        .manager
        .store()
        .list_events_after(id, query.after_seq, limit)
        .await?;
    Ok(Json(serde_json::json!({ "events": events })))
}

#[derive(Deserialize)]
struct StreamQuery {
    #[serde(default)]
    after_seq: u64,
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum JobStreamFrame {
    Event { event: JobEvent },
    ReplayComplete { last_seq: u64 },
}

async fn job_stream_ws(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Query(query): Query<StreamQuery>,
) -> Result<Response, ApiError> {
    let _ = state
        .manager
        .store()
        .get_job(id)
        .await?
        .ok_or(BurlError::JobNotFound(id))?;

    let after_seq = query.after_seq;
    Ok(ws.on_upgrade(move |socket| handle_job_socket(socket, state.manager, id, after_seq)))
}

async fn handle_job_socket(
    socket: WebSocket,
    manager: Arc<JobManager>,
    job_id: Uuid,
    after_seq: u64,
) {
    let (mut ws_tx, mut ws_rx) = socket.split();

    let mut live_rx = manager.subscribe_job(job_id).await;
    let mut last_sent_seq = after_seq;

    const BATCH_SIZE: u32 = 500;
    loop {
        let batch = match manager
            .store()
            .list_events_after(job_id, last_sent_seq, BATCH_SIZE)
            .await
        {
            Ok(b) => b,
            Err(e) => {
                warn!(job_id = %job_id, error = %e, "replay query failed");
                return;
            }
        };

        let count = batch.len();
        for ev in batch {
            last_sent_seq = ev.seq;
            if send_frame(&mut ws_tx, &JobStreamFrame::Event { event: ev })
                .await
                .is_err()
            {
                return;
            }
        }

        if (count as u32) < BATCH_SIZE {
            break;
        }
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

    loop {
        tokio::select! {
            recv = live_rx.recv() => {
                match recv {
                    Ok(ev) => {
                        if ev.seq <= last_sent_seq {
                            continue;
                        }
                        last_sent_seq = ev.seq;
                        if send_frame(&mut ws_tx, &JobStreamFrame::Event { event: ev }).await.is_err() {
                            break;
                        }
                    }
                    Err(RecvError::Lagged(skipped)) => {
                        debug!(job_id = %job_id, skipped = skipped, "live ws lagged; catching up from store");
                        loop {
                            let Ok(catchup) = manager
                                .store()
                                .list_events_after(job_id, last_sent_seq, BATCH_SIZE)
                                .await
                            else {
                                return;
                            };
                            let n = catchup.len();
                            for ev in catchup {
                                last_sent_seq = ev.seq;
                                if send_frame(&mut ws_tx, &JobStreamFrame::Event { event: ev }).await.is_err() {
                                    return;
                                }
                            }
                            if (n as u32) < BATCH_SIZE {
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

async fn send_frame<T: Serialize>(
    ws_tx: &mut futures_util::stream::SplitSink<WebSocket, Message>,
    frame: &T,
) -> Result<(), ()> {
    let text = serde_json::to_string(frame).map_err(|_| ())?;
    ws_tx.send(Message::Text(text.into())).await.map_err(|_| ())
}

async fn dashboard_stream_ws(ws: WebSocketUpgrade, State(state): State<AppState>) -> Response {
    ws.on_upgrade(move |socket| handle_dashboard_socket(socket, state.manager))
}

async fn handle_dashboard_socket(socket: WebSocket, manager: Arc<JobManager>) {
    let (mut ws_tx, mut ws_rx) = socket.split();
    let mut rx = manager.subscribe_dashboard();

    if let Ok(jobs) = manager.store().list_jobs().await {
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
            recv = rx.recv() => {
                match recv {
                    Ok(ev) => {
                        if send_frame(&mut ws_tx, &ev).await.is_err() {
                            break;
                        }
                    }
                    Err(RecvError::Lagged(_)) => {
                        if let Ok(jobs) = manager.store().list_jobs().await {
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

struct ApiError(BurlError);

impl From<BurlError> for ApiError {
    fn from(value: BurlError) -> Self {
        Self(value)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = match &self.0 {
            BurlError::JobNotFound(_) => StatusCode::NOT_FOUND,
            BurlError::InvalidRequest(_) => StatusCode::BAD_REQUEST,
            BurlError::InvalidState(_) => StatusCode::CONFLICT,
            BurlError::Agent(_) => StatusCode::BAD_REQUEST,
            BurlError::Runner(_) | BurlError::Store(_) | BurlError::Io(_) => {
                StatusCode::INTERNAL_SERVER_ERROR
            }
        };
        (
            status,
            Json(serde_json::json!({ "error": self.0.to_string() })),
        )
            .into_response()
    }
}
