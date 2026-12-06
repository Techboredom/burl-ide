use crate::audit;
use crate::manager::{JobManager, WorkspaceTarget};
use crate::metrics::{Metrics, WsKind};
use crate::pty::{PtyManager, PtySession};
use crate::ratelimit::IpRateLimiter;
use crate::repos::{self, CloneRepoRequest};
use crate::settings::{
    SettingsService, UpsertGitCredentialRequest, UpsertModelProviderRequest,
    UpsertPolicyRuleRequest, UpsertRuntimeConfigRequest, WriteCliConfigRequest,
};
use crate::workspace::{
    self, GitCheckoutRequest, GitCommitRequest, GitCreatePrRequest, GitDiscardRequest,
    GitPathRequest, MkdirRequest, RenamePathRequest, WriteFileRequest,
};
use axum::extract::connect_info::ConnectInfo;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, Request, State};
use axum::http::{header, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use burl_core::{
    constant_time_eq, AgentKind, ApprovalDecisionRequest, AuditQueryFilter, BurlError,
    CreateJobRequest, JobEvent, NoticeLevel, RemoteTerminal, ResumeJobRequest, SteerJobRequest,
};
use burl_store::LATEST_SCHEMA_VERSION;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::broadcast::error::RecvError;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};
use uuid::Uuid;

#[derive(Clone)]
pub struct AppState {
    pub manager: Arc<JobManager>,
    pub settings: Arc<SettingsService>,
    pub pty: Arc<PtyManager>,
    pub metrics: Arc<Metrics>,
    pub rate_limiter: Arc<IpRateLimiter>,
    pub shutting_down: Arc<AtomicBool>,
    pub shutdown_token: CancellationToken,
    pub metrics_public: bool,
    pub auth_token: Option<String>,
    pub trusted_auth_header: Option<String>,
    pub trusted_proxy_ips: Arc<Vec<IpAddr>>,
    pub allowed_origins: Arc<Vec<String>>,
    pub is_loopback_bind: bool,
}

fn metrics_subrouter(state: &AppState) -> Router<AppState> {
    let mut r = Router::new().route("/metrics", get(prometheus_metrics));
    if !state.metrics_public {
        r = r.route_layer(middleware::from_fn_with_state(
            state.clone(),
            auth_middleware,
        ));
    }
    r
}

/// Prometheus `/metrics` router (mounted at root `/metrics` as well as `/api/v1/metrics`).
/// Requires authentication when auth is enabled unless `--metrics-public` is set.
pub fn metrics_router(state: AppState) -> Router {
    metrics_subrouter(&state).with_state(state)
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
        .route("/jobs/{id}/audit", get(get_job_audit))
        .route("/jobs/{id}/audit/export", get(export_job_audit))
        .route("/audit/commands", get(list_audit_commands))
        .route("/audit/changes", get(list_audit_changes))
        .route("/audit/export", get(export_global_audit))
        .route("/jobs/{id}/stream", get(job_stream_ws))
        .route("/jobs/{id}/files", get(list_files))
        .route("/jobs/{id}/files/index", get(list_file_index))
        .route("/jobs/{id}/files/search", get(search_files))
        .route("/jobs/{id}/files/mkdir", post(mkdir_workspace))
        .route("/jobs/{id}/files/rename", post(rename_workspace_path))
        .route(
            "/jobs/{id}/file",
            get(read_file).put(write_file).delete(delete_workspace_file),
        )
        .route("/jobs/{id}/git/status", get(git_status))
        .route("/jobs/{id}/git/diff", get(git_diff))
        .route("/jobs/{id}/git/stage", post(git_stage))
        .route("/jobs/{id}/git/unstage", post(git_unstage))
        .route("/jobs/{id}/git/discard", post(git_discard))
        .route("/jobs/{id}/git/branches", get(git_branches))
        .route("/jobs/{id}/git/checkout", post(git_checkout))
        .route("/jobs/{id}/git/fetch", post(git_fetch))
        .route("/jobs/{id}/git/pull", post(git_pull))
        .route("/jobs/{id}/git/log", get(git_log))
        .route("/jobs/{id}/git/commit", post(git_commit))
        .route("/jobs/{id}/git/push", post(git_push))
        .route("/jobs/{id}/git/pr", post(git_create_pr))
        .route("/repos", get(list_repos))
        .route("/repos/clone", post(clone_repo))
        .route("/models", get(discover_models))
        .route(
            "/settings/git-credentials",
            get(list_git_credentials).post(upsert_git_credential),
        )
        .route(
            "/settings/git-credentials/{id}",
            delete(delete_git_credential),
        )
        .route(
            "/settings/providers",
            get(list_providers).post(upsert_provider),
        )
        .route("/settings/providers/{id}", delete(delete_provider))
        .route("/settings/providers/{id}/test", post(test_provider))
        .route("/settings/runtimes", get(list_runtimes))
        .route("/settings/runtimes/{kind}", put(upsert_runtime))
        .route("/settings/runtimes/{kind}/test", post(test_runtime))
        .route(
            "/settings/cli-config/{tool}",
            get(read_cli_config).put(write_cli_config),
        )
        .route("/settings/cli-config/{tool}/sync", post(sync_cli_config))
        .route(
            "/settings/policies",
            get(list_policies).post(upsert_policy),
        )
        .route("/settings/policies/reset", post(reset_policies))
        .route("/settings/policies/{id}", delete(delete_policy))
        .route("/jobs/{id}/terminal", get(terminal_ws))
        .route("/stream", get(dashboard_stream_ws))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            auth_middleware,
        ))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            rate_limit_middleware,
        ));

    Router::new()
        .route("/health", get(health))
        .route("/health/live", get(health_live))
        .route("/health/ready", get(health_ready))
        .merge(metrics_subrouter(&state))
        .merge(protected)
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            origin_and_host_guard,
        ))
        .with_state(state)
}

fn is_websocket_upgrade(req: &Request) -> bool {
    req.headers()
        .get(header::UPGRADE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("websocket"))
}

fn is_loopback_authority(authority: &str) -> bool {
    let trimmed = authority.trim();
    let host_only = if let Some(rest) = trimmed.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else if trimmed.matches(':').count() > 1 {
        // Bare IPv6 literal without port brackets (e.g. `::1`)
        trimmed
    } else {
        trimmed.split(':').next().unwrap_or("")
    };
    matches!(
        host_only.to_ascii_lowercase().as_str(),
        "localhost" | "127.0.0.1" | "::1"
    )
}

/// Only enforce strict loopback-only `Host` checking when bound to loopback WITHOUT any auth
/// configured (neither Bearer token nor trusted proxy auth header).
fn should_enforce_loopback_host_guard(
    is_loopback_bind: bool,
    has_auth_token: bool,
    has_trusted_auth_header: bool,
) -> bool {
    is_loopback_bind && !has_auth_token && !has_trusted_auth_header
}

fn origin_is_allowed(
    origin: &str,
    host_header: Option<&str>,
    allowed_origins: &[String],
    is_loopback_bind: bool,
) -> bool {
    let origin_trimmed = origin.trim().trim_end_matches('/');
    if origin_trimmed.is_empty() || origin_trimmed.eq_ignore_ascii_case("null") {
        return false;
    }

    if allowed_origins.iter().any(|ao| {
        ao.trim_end_matches('/')
            .eq_ignore_ascii_case(origin_trimmed)
    }) {
        return true;
    }

    let Some(authority) = origin_trimmed
        .strip_prefix("http://")
        .or_else(|| origin_trimmed.strip_prefix("https://"))
        .and_then(|rest| rest.split('/').next())
    else {
        return false;
    };

    if let Some(host) = host_header.map(str::trim) {
        if authority.eq_ignore_ascii_case(host) {
            return true;
        }
    }

    // Support local Vite dev proxy (`http://localhost:5173` -> `http://127.0.0.1:3080`)
    // while blocking all external web origins (`https://evil.example`).
    if is_loopback_bind && is_loopback_authority(authority) {
        return true;
    }

    false
}

/// Protects local dev mode and authenticated sessions against DNS rebinding,
/// cross-site WebSocket hijacking (CSWSH), and drive-by cross-origin requests.
async fn origin_and_host_guard(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    let host_header = req
        .headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok());

    // 1. Prevent DNS rebinding when bound to loopback without authentication.
    if should_enforce_loopback_host_guard(
        state.is_loopback_bind,
        state.auth_token.is_some(),
        state.trusted_auth_header.is_some(),
    ) {
        let host_ok = host_header.is_some_and(is_loopback_authority);
        if !host_ok {
            warn!(host = ?host_header, "blocked potential DNS rebinding request with non-loopback Host header");
            return (
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({ "error": "forbidden: invalid Host header for loopback listener" })),
            )
                .into_response();
        }
    }

    // 2. Enforce Origin check whenever an `Origin` header is sent by a browser.
    if let Some(origin_val) = req
        .headers()
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
    {
        if !origin_is_allowed(
            origin_val,
            host_header,
            &state.allowed_origins,
            state.is_loopback_bind,
        ) {
            warn!(origin = %origin_val, host = ?host_header, "blocked cross-origin API/WebSocket request");
            return (
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({ "error": "forbidden: cross-origin request rejected" })),
            )
                .into_response();
        }
    } else {
        // 3. Even if `Origin` was stripped, reject browser `Sec-Fetch-Site: cross-site` on mutations or WS upgrades.
        let is_sensitive = is_websocket_upgrade(&req)
            || matches!(
                *req.method(),
                Method::POST | Method::PUT | Method::DELETE | Method::PATCH
            );
        if is_sensitive {
            let is_cross_site = req
                .headers()
                .get("sec-fetch-site")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|s| s.eq_ignore_ascii_case("cross-site"));
            if is_cross_site {
                warn!("blocked cross-site browser request via Sec-Fetch-Site");
                return (
                    StatusCode::FORBIDDEN,
                    Json(serde_json::json!({ "error": "forbidden: cross-site request rejected" })),
                )
                    .into_response();
            }
        }
    }

    next.run(req).await
}

async fn rate_limit_middleware(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    state.metrics.inc_http_request();

    let mut remaining_header: Option<HeaderValue> = None;
    if state.rate_limiter.is_enabled() {
        if let Some(ci) = req.extensions().get::<ConnectInfo<SocketAddr>>() {
            let client_ip = state.rate_limiter.extract_client_ip(ci.0.ip(), req.headers());
            let decision = state.rate_limiter.check(client_ip);
            if !decision.allowed {
                state.metrics.inc_http_rate_limited();
                let mut resp = (
                    StatusCode::TOO_MANY_REQUESTS,
                    Json(serde_json::json!({
                        "error": "rate limit exceeded",
                        "retry_after_secs": decision.retry_after_secs,
                    })),
                )
                    .into_response();
                if let Ok(val) = HeaderValue::from_str(&decision.retry_after_secs.to_string()) {
                    resp.headers_mut().insert(header::RETRY_AFTER, val);
                }
                return resp;
            }
            remaining_header = HeaderValue::from_str(&decision.remaining.to_string()).ok();
        }
    }

    let mut resp = next.run(req).await;
    if let Some(val) = remaining_header {
        resp.headers_mut().insert(
            axum::http::HeaderName::from_static("x-ratelimit-remaining"),
            val,
        );
    }
    resp
}

async fn auth_middleware(State(state): State<AppState>, req: Request, next: Next) -> Response {
    if state.auth_token.is_none() && state.trusted_auth_header.is_none() {
        return next.run(req).await;
    }

    // 1. Trusted reverse-proxy identity header (ONLY honored from explicitly trusted proxy IPs)
    if let Some(trusted_header) = state.trusted_auth_header.as_deref() {
        let peer_trusted = req
            .extensions()
            .get::<ConnectInfo<SocketAddr>>()
            .is_some_and(|ci| state.trusted_proxy_ips.contains(&ci.0.ip()));

        if peer_trusted {
            let trusted_ok = req
                .headers()
                .get(trusted_header)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| !v.trim().is_empty());
            if trusted_ok {
                return next.run(req).await;
            }
        }
    }

    // 2. Constant-time Bearer token check (`Authorization: Bearer <token>`)
    if let Some(expected) = state.auth_token.as_deref() {
        let header_ok = req
            .headers()
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .is_some_and(|tok| constant_time_eq(tok.as_bytes(), expected.as_bytes()));

        if header_ok {
            return next.run(req).await;
        }

        // Only allow `?token=<secret>` query parameter on WebSocket upgrade handshakes
        // (since browser `WebSocket` API cannot set custom `Authorization` headers).
        if is_websocket_upgrade(&req) {
            let query_ok = req.uri().query().is_some_and(|q| {
                q.split('&').any(|pair| {
                    pair.split_once('=').is_some_and(|(k, v)| {
                        k == "token" && constant_time_eq(v.as_bytes(), expected.as_bytes())
                    })
                })
            });

            if query_ok {
                return next.run(req).await;
            }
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
    db_ok: bool,
    shutting_down: bool,
}

async fn ping_store_with_timeout(state: &AppState) -> bool {
    tokio::time::timeout(Duration::from_secs(3), state.manager.store().ping())
        .await
        .map(|res| res.is_ok())
        .unwrap_or(false)
}

async fn health(State(state): State<AppState>) -> (StatusCode, Json<HealthResponse>) {
    let shutting_down = state.shutting_down.load(Ordering::SeqCst);
    let db_ok = ping_store_with_timeout(&state).await;
    let healthy = !shutting_down && db_ok;
    let code = if healthy {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (
        code,
        Json(HealthResponse {
            status: if healthy { "ok" } else { "unhealthy" },
            version: env!("CARGO_PKG_VERSION"),
            auth_required: state.auth_token.is_some() || state.trusted_auth_header.is_some(),
            db_ok,
            shutting_down,
        }),
    )
}

async fn health_live() -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "status": "ok",
        "version": env!("CARGO_PKG_VERSION"),
    }))
}

async fn health_ready(State(state): State<AppState>) -> (StatusCode, Json<serde_json::Value>) {
    let shutting_down = state.shutting_down.load(Ordering::SeqCst);
    if shutting_down {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({
                "status": "draining",
                "db_ok": false,
                "shutting_down": true,
            })),
        );
    }

    let db_ok = ping_store_with_timeout(&state).await;
    if db_ok {
        (
            StatusCode::OK,
            Json(serde_json::json!({
                "status": "ready",
                "db_ok": true,
                "shutting_down": false,
            })),
        )
    } else {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({
                "status": "not_ready",
                "db_ok": false,
                "shutting_down": false,
            })),
        )
    }
}

async fn prometheus_metrics(State(state): State<AppState>) -> Result<Response, ApiError> {
    let snapshot = state.manager.store().metrics_snapshot().await?;
    let schema_version = state
        .manager
        .store()
        .applied_migrations()
        .await
        .ok()
        .and_then(|v| v.last().map(|m| m.version))
        .unwrap_or(LATEST_SCHEMA_VERSION);

    let body = state.metrics.render_prometheus(
        &snapshot,
        schema_version,
        state.manager.runner_name(),
        state.manager.store().backend_name(),
    );
    let mut resp = (StatusCode::OK, body).into_response();
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; version=0.0.4; charset=utf-8"),
    );
    Ok(resp)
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
    schema_version: i64,
    max_job_age_secs: Option<u64>,
    max_audit_age_secs: Option<u64>,
    audit_webhook_enabled: bool,
    max_jobs: Option<usize>,
    rate_limit_rps: f64,
    k8s_pvc_mounted: bool,
    encryption_source: &'static str,
}

async fn server_info(State(state): State<AppState>) -> Json<ServerInfoResponse> {
    let schema_version = state
        .manager
        .store()
        .applied_migrations()
        .await
        .ok()
        .and_then(|v| v.last().map(|m| m.version))
        .unwrap_or(LATEST_SCHEMA_VERSION);

    Json(ServerInfoResponse {
        version: env!("CARGO_PKG_VERSION"),
        default_repo_path: state.manager.default_repo_path().display().to_string(),
        runner: state.manager.runner_name(),
        store: state.manager.store().backend_name(),
        notifications_enabled: state.manager.notifier().is_enabled(),
        max_concurrent_jobs: state.manager.max_concurrent_jobs(),
        default_max_turns: state.manager.default_max_turns(),
        default_max_cost_usd: state.manager.default_max_cost_usd(),
        schema_version,
        max_job_age_secs: state.manager.max_job_age_secs(),
        max_audit_age_secs: state.manager.max_audit_age_secs(),
        audit_webhook_enabled: state.manager.audit().webhook_enabled(),
        max_jobs: state.manager.max_jobs(),
        rate_limit_rps: state.rate_limiter.rps(),
        k8s_pvc_mounted: state.manager.k8s_pvc_mounted(),
        encryption_source: state.settings.encryption_source(),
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

async fn list_agents(State(state): State<AppState>) -> Json<serde_json::Value> {
    let mut presets = burl_agent::list_presets();
    let runtime_cfgs = state
        .settings
        .list_runtime_configs()
        .await
        .unwrap_or_default();
    let native_provider = state.settings.resolve_native_provider(None).await;

    for preset in &mut presets {
        if preset.kind == AgentKind::Native {
            if let Some(ref cfg) = native_provider {
                preset.available = true;
                preset.resolved_binary = Some(format!("{:?} · {}", cfg.provider, cfg.model));
            }
        } else if let Some(rc) = runtime_cfgs.iter().find(|c| c.kind == preset.kind) {
            if let Some(ref bin) = rc.binary_path {
                if preset.kind == AgentKind::Acp {
                    if let Some((prog, args)) = burl_agent::acp::resolve_acp_command(Some(bin)) {
                        preset.available = true;
                        preset.resolved_binary = Some(if args.is_empty() {
                            prog
                        } else {
                            format!("{prog} {}", args.join(" "))
                        });
                    }
                } else if let Some(found) = burl_agent::resolve_binary(preset.kind, Some(bin)) {
                    preset.available = true;
                    preset.resolved_binary = Some(found.display().to_string());
                }
            }
        }
    }

    Json(serde_json::json!({
        "agents": presets,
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

// --- Workspace Files & Git Endpoints (Local, K8s Shared PVC, and K8s pods/exec) ---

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
    let entries = match state.manager.resolve_job_workspace_target(id).await? {
        WorkspaceTarget::Local(ws) => workspace::list_directory(&ws, &query.path)?,
        WorkspaceTarget::RemoteExec(job_id) => {
            workspace::list_directory_remote(state.manager.runner().as_ref(), job_id, &query.path)
                .await?
        }
    };
    Ok(Json(serde_json::json!({
        "path": if query.path.trim().is_empty() { "." } else { query.path.trim() },
        "entries": entries,
    })))
}

async fn list_file_index(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let files = match state.manager.resolve_job_workspace_target(id).await? {
        WorkspaceTarget::Local(ws) => {
            tokio::task::spawn_blocking(move || workspace::list_file_index(&ws))
                .await
                .map_err(|e| BurlError::Runner(format!("file index task failed: {e}")))??
        }
        WorkspaceTarget::RemoteExec(job_id) => {
            workspace::list_file_index_remote(state.manager.runner().as_ref(), job_id).await?
        }
    };
    Ok(Json(serde_json::json!({ "files": files })))
}

async fn read_file(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Query(query): Query<PathQuery>,
) -> Result<Json<workspace::FileContentResponse>, ApiError> {
    let res = match state.manager.resolve_job_workspace_target(id).await? {
        WorkspaceTarget::Local(ws) => workspace::read_workspace_file(&ws, &query.path)?,
        WorkspaceTarget::RemoteExec(job_id) => {
            workspace::read_workspace_file_remote(
                state.manager.runner().as_ref(),
                job_id,
                &query.path,
            )
            .await?
        }
    };
    Ok(Json(res))
}

async fn write_file(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<WriteFileRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    match state.manager.resolve_job_workspace_target(id).await? {
        WorkspaceTarget::Local(ws) => workspace::write_workspace_file(&ws, &req)?,
        WorkspaceTarget::RemoteExec(job_id) => {
            workspace::write_workspace_file_remote(state.manager.runner().as_ref(), job_id, &req)
                .await?
        }
    }
    Ok(Json(serde_json::json!({ "ok": true, "path": req.path })))
}

async fn git_status(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<workspace::GitStatusResponse>, ApiError> {
    let status = match state.manager.resolve_job_workspace_target(id).await? {
        WorkspaceTarget::Local(ws) => workspace::git_status(&ws).await?,
        WorkspaceTarget::RemoteExec(job_id) => {
            workspace::git_status_remote(state.manager.runner().as_ref(), job_id).await?
        }
    };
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
    let diff = match state.manager.resolve_job_workspace_target(id).await? {
        WorkspaceTarget::Local(ws) => workspace::git_diff(&ws, query.path.as_deref()).await?,
        WorkspaceTarget::RemoteExec(job_id) => {
            workspace::git_diff_remote(
                state.manager.runner().as_ref(),
                job_id,
                query.path.as_deref(),
            )
            .await?
        }
    };
    Ok(Json(diff))
}

async fn git_commit(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<GitCommitRequest>,
) -> Result<Json<workspace::GitActionResponse>, ApiError> {
    let res = match state.manager.resolve_job_workspace_target(id).await? {
        WorkspaceTarget::Local(ws) => workspace::git_commit(&ws, &req).await?,
        WorkspaceTarget::RemoteExec(job_id) => {
            workspace::git_commit_remote(state.manager.runner().as_ref(), job_id, &req).await?
        }
    };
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
    let res = match state.manager.resolve_job_workspace_target(id).await? {
        WorkspaceTarget::Local(ws) => {
            let origin = workspace::git_remote_origin_url(&ws).await;
            let auth = state
                .settings
                .resolve_git_auth(origin.as_deref(), None)
                .await?;
            workspace::git_push_with_auth(&ws, auth.as_ref()).await?
        }
        WorkspaceTarget::RemoteExec(job_id) => {
            workspace::git_push_remote(state.manager.runner().as_ref(), job_id).await?
        }
    };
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
    let res = match state.manager.resolve_job_workspace_target(id).await? {
        WorkspaceTarget::Local(ws) => workspace::git_create_pr(&ws, &req).await?,
        WorkspaceTarget::RemoteExec(job_id) => {
            workspace::git_create_pr_remote(state.manager.runner().as_ref(), job_id, &req).await?
        }
    };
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


// --- Phase 7B: Workspace Search, File CRUD & Expanded Git ---

#[derive(Deserialize)]
struct SearchQuery {
    #[serde(default)]
    q: String,
    #[serde(default = "workspace::default_search_limit")]
    limit: usize,
}

async fn search_files(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Query(query): Query<SearchQuery>,
) -> Result<Json<workspace::WorkspaceSearchResponse>, ApiError> {
    let res = match state.manager.resolve_job_workspace_target(id).await? {
        WorkspaceTarget::Local(ws) => {
            let q = query.q.clone();
            let limit = query.limit;
            tokio::task::spawn_blocking(move || workspace::search_workspace(&ws, &q, limit))
                .await
                .map_err(|e| BurlError::Runner(format!("workspace search task failed: {e}")))??
        }
        WorkspaceTarget::RemoteExec(job_id) => {
            workspace::search_workspace_remote(
                state.manager.runner().as_ref(),
                job_id,
                &query.q,
                query.limit,
            )
            .await?
        }
    };
    Ok(Json(res))
}

async fn mkdir_workspace(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<MkdirRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let created = match state.manager.resolve_job_workspace_target(id).await? {
        WorkspaceTarget::Local(ws) => workspace::create_directory(&ws, &req.path)?,
        WorkspaceTarget::RemoteExec(job_id) => {
            workspace::create_directory_remote(state.manager.runner().as_ref(), job_id, &req.path)
                .await?
        }
    };
    Ok(Json(serde_json::json!({ "ok": true, "path": created })))
}

async fn rename_workspace_path(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<RenamePathRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    match state.manager.resolve_job_workspace_target(id).await? {
        WorkspaceTarget::Local(ws) => workspace::rename_path(&ws, &req)?,
        WorkspaceTarget::RemoteExec(job_id) => {
            workspace::rename_path_remote(state.manager.runner().as_ref(), job_id, &req).await?
        }
    }
    Ok(Json(serde_json::json!({ "ok": true, "from": req.from, "to": req.to })))
}

async fn delete_workspace_file(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Query(query): Query<PathQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    match state.manager.resolve_job_workspace_target(id).await? {
        WorkspaceTarget::Local(ws) => workspace::delete_path(&ws, &query.path)?,
        WorkspaceTarget::RemoteExec(job_id) => {
            workspace::delete_path_remote(state.manager.runner().as_ref(), job_id, &query.path)
                .await?
        }
    }
    Ok(Json(serde_json::json!({ "ok": true, "path": query.path })))
}

async fn git_stage(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<GitPathRequest>,
) -> Result<Json<workspace::GitActionResponse>, ApiError> {
    let res = match state.manager.resolve_job_workspace_target(id).await? {
        WorkspaceTarget::Local(ws) => workspace::git_stage(&ws, &req).await?,
        WorkspaceTarget::RemoteExec(job_id) => {
            workspace::git_stage_remote(state.manager.runner().as_ref(), job_id, &req).await?
        }
    };
    Ok(Json(res))
}

async fn git_unstage(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<GitPathRequest>,
) -> Result<Json<workspace::GitActionResponse>, ApiError> {
    let res = match state.manager.resolve_job_workspace_target(id).await? {
        WorkspaceTarget::Local(ws) => workspace::git_unstage(&ws, &req).await?,
        WorkspaceTarget::RemoteExec(job_id) => {
            workspace::git_unstage_remote(state.manager.runner().as_ref(), job_id, &req).await?
        }
    };
    Ok(Json(res))
}

async fn git_discard(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<GitDiscardRequest>,
) -> Result<Json<workspace::GitActionResponse>, ApiError> {
    let res = match state.manager.resolve_job_workspace_target(id).await? {
        WorkspaceTarget::Local(ws) => workspace::git_discard(&ws, &req).await?,
        WorkspaceTarget::RemoteExec(job_id) => {
            workspace::git_discard_remote(state.manager.runner().as_ref(), job_id, &req).await?
        }
    };
    Ok(Json(res))
}

async fn git_branches(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<workspace::GitBranchesResponse>, ApiError> {
    let res = match state.manager.resolve_job_workspace_target(id).await? {
        WorkspaceTarget::Local(ws) => workspace::git_branches(&ws).await?,
        WorkspaceTarget::RemoteExec(job_id) => {
            workspace::git_branches_remote(state.manager.runner().as_ref(), job_id).await?
        }
    };
    Ok(Json(res))
}

async fn git_checkout(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<GitCheckoutRequest>,
) -> Result<Json<workspace::GitActionResponse>, ApiError> {
    let res = match state.manager.resolve_job_workspace_target(id).await? {
        WorkspaceTarget::Local(ws) => workspace::git_checkout(&ws, &req).await?,
        WorkspaceTarget::RemoteExec(job_id) => {
            workspace::git_checkout_remote(state.manager.runner().as_ref(), job_id, &req).await?
        }
    };
    state
        .manager
        .emit_notice(id, NoticeLevel::Info, format!("Git checkout: {}", res.output))
        .await;
    Ok(Json(res))
}

async fn git_fetch(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<workspace::GitActionResponse>, ApiError> {
    let res = match state.manager.resolve_job_workspace_target(id).await? {
        WorkspaceTarget::Local(ws) => {
            let origin = workspace::git_remote_origin_url(&ws).await;
            let auth = state
                .settings
                .resolve_git_auth(origin.as_deref(), None)
                .await?;
            workspace::git_fetch(&ws, auth.as_ref()).await?
        }
        WorkspaceTarget::RemoteExec(job_id) => {
            workspace::git_fetch_remote(state.manager.runner().as_ref(), job_id).await?
        }
    };
    Ok(Json(res))
}

async fn git_pull(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<workspace::GitActionResponse>, ApiError> {
    let res = match state.manager.resolve_job_workspace_target(id).await? {
        WorkspaceTarget::Local(ws) => {
            let origin = workspace::git_remote_origin_url(&ws).await;
            let auth = state
                .settings
                .resolve_git_auth(origin.as_deref(), None)
                .await?;
            workspace::git_pull(&ws, auth.as_ref()).await?
        }
        WorkspaceTarget::RemoteExec(job_id) => {
            workspace::git_pull_remote(state.manager.runner().as_ref(), job_id).await?
        }
    };
    state
        .manager
        .emit_notice(id, NoticeLevel::Info, format!("Git pull: {}", res.output))
        .await;
    Ok(Json(res))
}

#[derive(Deserialize)]
struct GitLogQuery {
    #[serde(default = "default_git_log_limit")]
    limit: usize,
}

fn default_git_log_limit() -> usize {
    30
}

async fn git_log(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Query(query): Query<GitLogQuery>,
) -> Result<Json<workspace::GitLogResponse>, ApiError> {
    let res = match state.manager.resolve_job_workspace_target(id).await? {
        WorkspaceTarget::Local(ws) => workspace::git_log(&ws, query.limit).await?,
        WorkspaceTarget::RemoteExec(job_id) => {
            workspace::git_log_remote(state.manager.runner().as_ref(), job_id, query.limit).await?
        }
    };
    Ok(Json(res))
}

// --- Phase 7B: Managed Repositories ---

async fn list_repos(State(state): State<AppState>) -> Json<serde_json::Value> {
    let repos = repos::discover_repos(
        state.manager.repos_dir(),
        state.manager.allowed_repo_roots(),
        state.manager.default_repo_path(),
    )
    .await;
    Json(serde_json::json!({ "repos": repos }))
}

async fn clone_repo(
    State(state): State<AppState>,
    Json(req): Json<CloneRepoRequest>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let auth = state
        .settings
        .resolve_git_auth(Some(&req.url), req.credential_id.as_deref())
        .await?;
    let repo = repos::clone_or_fetch_repo(
        state.manager.repos_dir(),
        &req.url,
        req.name.as_deref(),
        auth.as_ref(),
    )
    .await?;
    Ok((StatusCode::CREATED, Json(serde_json::json!({ "repo": repo }))))
}

// --- Phase 7B: Settings (Git Credentials, Model Providers, CLI Runtimes & OpenCode/Pi Config) ---

async fn list_git_credentials(
    State(state): State<AppState>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let credentials = state.settings.list_git_credentials().await?;
    Ok(Json(serde_json::json!({ "credentials": credentials })))
}

async fn upsert_git_credential(
    State(state): State<AppState>,
    Json(req): Json<UpsertGitCredentialRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let credential = state.settings.upsert_git_credential(req).await?;
    Ok(Json(serde_json::json!({ "credential": credential })))
}

async fn delete_git_credential(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    state.settings.delete_git_credential(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn list_providers(
    State(state): State<AppState>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let providers = state.settings.list_providers().await?;
    Ok(Json(serde_json::json!({ "providers": providers })))
}

async fn upsert_provider(
    State(state): State<AppState>,
    Json(req): Json<UpsertModelProviderRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let provider = state.settings.upsert_provider(req).await?;
    Ok(Json(serde_json::json!({ "provider": provider })))
}

async fn delete_provider(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    state.settings.delete_provider(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn test_provider(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let result = state.settings.test_provider(&id).await?;
    Ok(Json(serde_json::json!({ "result": result })))
}

async fn discover_models(
    State(state): State<AppState>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let models = state.settings.discover_models().await?;
    Ok(Json(serde_json::json!({ "models": models })))
}

fn parse_agent_kind(raw: &str) -> Result<AgentKind, ApiError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "claude-code" => Ok(AgentKind::ClaudeCode),
        "opencode" => Ok(AgentKind::OpenCode),
        "pi" => Ok(AgentKind::Pi),
        "antigravity" => Ok(AgentKind::Antigravity),
        "acp" => Ok(AgentKind::Acp),
        "native" => Ok(AgentKind::Native),
        "custom-shell" => Ok(AgentKind::CustomShell),
        other => Err(ApiError(BurlError::InvalidRequest(format!(
            "unknown agent runtime '{other}'"
        )))),
    }
}

async fn list_runtimes(
    State(state): State<AppState>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let runtimes = state.settings.list_runtime_configs().await?;
    Ok(Json(serde_json::json!({ "runtimes": runtimes })))
}

async fn upsert_runtime(
    State(state): State<AppState>,
    Path(kind_str): Path<String>,
    Json(req): Json<UpsertRuntimeConfigRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let kind = parse_agent_kind(&kind_str)?;
    let runtime = state.settings.upsert_runtime_config(kind, req).await?;
    Ok(Json(serde_json::json!({ "runtime": runtime })))
}

async fn test_runtime(
    State(state): State<AppState>,
    Path(kind_str): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let kind = parse_agent_kind(&kind_str)?;
    let result = state.settings.test_runtime(kind).await?;
    Ok(Json(serde_json::json!({ "result": result })))
}

async fn read_cli_config(
    State(state): State<AppState>,
    Path(tool): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let config = state.settings.read_cli_config(&tool)?;
    Ok(Json(serde_json::json!({ "config": config })))
}

async fn write_cli_config(
    State(state): State<AppState>,
    Path(tool): Path<String>,
    Json(req): Json<WriteCliConfigRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let config = state.settings.write_cli_config(&tool, &req.content)?;
    Ok(Json(serde_json::json!({ "config": config })))
}

async fn sync_cli_config(
    State(state): State<AppState>,
    Path(tool): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let config = state.settings.sync_cli_config_from_providers(&tool).await?;
    Ok(Json(serde_json::json!({ "config": config })))
}

// --- Phase 8C: Command & Path Policy Guardrails ---

async fn list_policies(
    State(state): State<AppState>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let rules = state.settings.list_policy_rules().await?;
    Ok(Json(serde_json::json!({ "rules": rules })))
}

async fn upsert_policy(
    State(state): State<AppState>,
    Json(req): Json<UpsertPolicyRuleRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let rule = state.settings.upsert_policy_rule(req).await?;
    Ok(Json(serde_json::json!({ "rule": rule })))
}

async fn delete_policy(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    state.settings.delete_policy_rule(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn reset_policies(
    State(state): State<AppState>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let rules = state.settings.reset_default_policy_rules().await?;
    Ok(Json(serde_json::json!({ "rules": rules })))
}

// --- Phase 8A/8B: Audit Trail Query & Compliance Export Endpoints ---

#[derive(Deserialize, Default)]
struct AuditExportFormatQuery {
    #[serde(default)]
    format: Option<String>,
}

#[derive(Deserialize, Default)]
struct GlobalAuditQuery {
    job_id: Option<Uuid>,
    repo: Option<String>,
    agent: Option<String>,
    path_glob: Option<String>,
    command: Option<String>,
    exit_status: Option<String>,
    since: Option<String>,
    until: Option<String>,
    limit: Option<i64>,
    format: Option<String>,
}

fn build_audit_filter(q: &GlobalAuditQuery) -> Result<AuditQueryFilter, ApiError> {
    let agent = match q.agent.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(a) => Some(parse_agent_kind(a)?),
        None => None,
    };
    let since = match q.since.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => Some(
            chrono::DateTime::parse_from_rfc3339(raw)
                .map(|dt| dt.with_timezone(&chrono::Utc))
                .map_err(|_| {
                    ApiError(BurlError::InvalidRequest(format!(
                        "invalid 'since' RFC-3339 timestamp: {raw}"
                    )))
                })?,
        ),
        None => None,
    };
    let until = match q.until.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => Some(
            chrono::DateTime::parse_from_rfc3339(raw)
                .map(|dt| dt.with_timezone(&chrono::Utc))
                .map_err(|_| {
                    ApiError(BurlError::InvalidRequest(format!(
                        "invalid 'until' RFC-3339 timestamp: {raw}"
                    )))
                })?,
        ),
        None => None,
    };

    Ok(AuditQueryFilter {
        job_id: q.job_id,
        repo: q
            .repo
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string),
        agent,
        path_glob: q
            .path_glob
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string),
        command: q
            .command
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string),
        exit_status: q
            .exit_status
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string),
        since,
        until,
        limit: q.limit.map(|l| l.clamp(1, 2000)),
    })
}

async fn get_job_audit(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<burl_core::JobAuditSummary>, ApiError> {
    let summary = state.manager.store().get_job_audit(id).await?;
    if summary.commands.is_empty() && summary.file_changes.is_empty() {
        let _ = state
            .manager
            .store()
            .get_job(id)
            .await?
            .ok_or(BurlError::JobNotFound(id))?;
    }
    Ok(Json(summary))
}

async fn export_job_audit(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Query(query): Query<AuditExportFormatQuery>,
) -> Result<Response, ApiError> {
    let summary = state.manager.store().get_job_audit(id).await?;
    if summary.commands.is_empty() && summary.file_changes.is_empty() {
        let _ = state
            .manager
            .store()
            .get_job(id)
            .await?
            .ok_or(BurlError::JobNotFound(id))?;
    }
    let fmt = query.format.as_deref().unwrap_or("json");
    let (content_type, ext, body) = audit::export_job_summary(&summary, fmt);
    let filename = format!("burl-audit-job-{}.{ext}", &id.to_string()[..8]);
    let mut resp = (StatusCode::OK, body).into_response();
    resp.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    if let Ok(disp) = HeaderValue::from_str(&format!("attachment; filename=\"{filename}\"")) {
        resp.headers_mut()
            .insert(header::CONTENT_DISPOSITION, disp);
    }
    Ok(resp)
}

async fn list_audit_commands(
    State(state): State<AppState>,
    Query(query): Query<GlobalAuditQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let filter = build_audit_filter(&query)?;
    let commands = state.manager.store().list_command_runs(&filter).await?;
    Ok(Json(serde_json::json!({ "commands": commands })))
}

async fn list_audit_changes(
    State(state): State<AppState>,
    Query(query): Query<GlobalAuditQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let filter = build_audit_filter(&query)?;
    let file_changes = state.manager.store().list_file_changes(&filter).await?;
    Ok(Json(serde_json::json!({ "file_changes": file_changes })))
}

async fn export_global_audit(
    State(state): State<AppState>,
    Query(query): Query<GlobalAuditQuery>,
) -> Result<Response, ApiError> {
    let filter = build_audit_filter(&query)?;
    let commands = state.manager.store().list_command_runs(&filter).await?;
    let file_changes = state.manager.store().list_file_changes(&filter).await?;
    let fmt = query.format.as_deref().unwrap_or("json");
    let (content_type, ext, body) = match fmt.to_ascii_lowercase().as_str() {
        "jsonl" | "ndjson" => (
            "application/x-ndjson; charset=utf-8",
            "jsonl",
            audit::export_audit_jsonl(&commands, &file_changes),
        ),
        "csv" => (
            "text/csv; charset=utf-8",
            "csv",
            audit::export_audit_csv(&commands, &file_changes),
        ),
        _ => (
            "application/json; charset=utf-8",
            "json",
            audit::export_audit_json(&commands, &file_changes, None),
        ),
    };
    let filename = format!("burl-audit-ledger.{ext}");
    let mut resp = (StatusCode::OK, body).into_response();
    resp.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    if let Ok(disp) = HeaderValue::from_str(&format!("attachment; filename=\"{filename}\"")) {
        resp.headers_mut()
            .insert(header::CONTENT_DISPOSITION, disp);
    }
    Ok(resp)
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
    if let Some(remote) = state
        .manager
        .open_remote_terminal(id, query.cols, query.rows)
        .await?
    {
        let metrics = Arc::clone(&state.metrics);
        let shutdown = state.shutdown_token.clone();
        return Ok(ws.on_upgrade(move |socket| {
            handle_remote_terminal_socket(socket, remote, metrics, shutdown)
        }));
    }

    let cwd = state.manager.resolve_job_workspace(id).await?;
    let session = state
        .pty
        .get_or_spawn(id, cwd, query.cols, query.rows)
        .await?;
    let metrics = Arc::clone(&state.metrics);
    let shutdown = state.shutdown_token.clone();
    Ok(ws.on_upgrade(move |socket| handle_terminal_socket(socket, session, metrics, shutdown)))
}

async fn handle_remote_terminal_socket(
    socket: WebSocket,
    mut remote: RemoteTerminal,
    metrics: Arc<Metrics>,
    shutdown: CancellationToken,
) {
    let _guard = metrics.track_ws(WsKind::Terminal);
    let (mut ws_tx, mut ws_rx) = socket.split();

    loop {
        tokio::select! {
            _ = shutdown.cancelled() => {
                let _ = ws_tx.send(Message::Close(None)).await;
                break;
            }
            chunk = remote.output_rx.recv() => {
                match chunk {
                    Some(bytes) => {
                        let text = String::from_utf8_lossy(&bytes).into_owned();
                        let frame = serde_json::json!({ "type": "output", "data": text });
                        if send_frame(&mut ws_tx, &frame).await.is_err() {
                            break;
                        }
                    }
                    None => break,
                }
            }
            incoming = ws_rx.next() => {
                match incoming {
                    Some(Ok(Message::Text(raw))) => {
                        if let Ok(frame) = serde_json::from_str::<TerminalClientFrame>(&raw) {
                            match frame {
                                TerminalClientFrame::Input { data } => {
                                    if remote.input_tx.send(data.into_bytes()).await.is_err() {
                                        break;
                                    }
                                }
                                TerminalClientFrame::Resize { cols, rows } => {
                                    let _ = remote.resize_tx.send((cols, rows)).await;
                                }
                            }
                        }
                    }
                    Some(Ok(Message::Binary(bytes))) => {
                        if remote.input_tx.send(bytes.to_vec()).await.is_err() {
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

async fn handle_terminal_socket(
    socket: WebSocket,
    session: Arc<PtySession>,
    metrics: Arc<Metrics>,
    shutdown: CancellationToken,
) {
    let _guard = metrics.track_ws(WsKind::Terminal);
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
            _ = shutdown.cancelled() => {
                let _ = ws_tx.send(Message::Close(None)).await;
                break;
            }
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
    let metrics = Arc::clone(&state.metrics);
    let shutdown = state.shutdown_token.clone();
    Ok(ws.on_upgrade(move |socket| {
        handle_job_socket(socket, state.manager, id, after_seq, metrics, shutdown)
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

async fn handle_job_socket(
    socket: WebSocket,
    manager: Arc<JobManager>,
    job_id: Uuid,
    after_seq: u64,
    metrics: Arc<Metrics>,
    shutdown: CancellationToken,
) {
    let _guard = metrics.track_ws(WsKind::Job);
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

    loop {
        tokio::select! {
            _ = shutdown.cancelled() => {
                let _ = ws_tx.send(Message::Close(None)).await;
                break;
            }
            recv = live_rx.recv() => {
                match recv {
                    Ok(ev) => {
                        if ev.seq <= last_sent_seq {
                            continue;
                        }
                        // Backfill any missed sequence gap (e.g. out-of-order PG NOTIFY delivery)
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

async fn dashboard_stream_ws(ws: WebSocketUpgrade, State(state): State<AppState>) -> Response {
    let metrics = Arc::clone(&state.metrics);
    let shutdown = state.shutdown_token.clone();
    ws.on_upgrade(move |socket| {
        handle_dashboard_socket(socket, state.manager, metrics, shutdown)
    })
}

async fn handle_dashboard_socket(
    socket: WebSocket,
    manager: Arc<JobManager>,
    metrics: Arc<Metrics>,
    shutdown: CancellationToken,
) {
    let _guard = metrics.track_ws(WsKind::Dashboard);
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
            _ = shutdown.cancelled() => {
                let _ = ws_tx.send(Message::Close(None)).await;
                break;
            }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_authority_check_handles_ports_and_rejects_rebind_domains() {
        assert!(is_loopback_authority("127.0.0.1:3080"));
        assert!(is_loopback_authority("localhost:3080"));
        assert!(is_loopback_authority("[::1]:3080"));
        assert!(is_loopback_authority("localhost"));

        assert!(!is_loopback_authority("evil-rebind.example.com:3080"));
        assert!(!is_loopback_authority("127.0.0.1.evil.com:3080"));
    }

    #[test]
    fn loopback_host_guard_disabled_when_trusted_proxy_header_or_token_configured() {
        assert!(should_enforce_loopback_host_guard(true, false, false));
        assert!(!should_enforce_loopback_host_guard(true, true, false));
        assert!(!should_enforce_loopback_host_guard(true, false, true));
        assert!(!should_enforce_loopback_host_guard(false, false, false));
    }

    #[test]
    fn origin_validation_blocks_cross_site_and_null_origins() {
        let allow: Vec<String> = vec!["https://burl.corp.internal".to_string()];

        // Same-origin & dev loopback allowed
        assert!(origin_is_allowed(
            "http://127.0.0.1:3080",
            Some("127.0.0.1:3080"),
            &allow,
            true
        ));
        assert!(origin_is_allowed(
            "http://localhost:5173",
            Some("127.0.0.1:3080"),
            &allow,
            true
        ));
        assert!(origin_is_allowed(
            "https://burl.corp.internal",
            Some("10.0.0.5:3080"),
            &allow,
            false
        ));

        // Drive-by external & sandboxed `null` origins blocked
        assert!(!origin_is_allowed(
            "https://evil.example",
            Some("127.0.0.1:3080"),
            &allow,
            true
        ));
        assert!(!origin_is_allowed(
            "null",
            Some("127.0.0.1:3080"),
            &allow,
            true
        ));
        assert!(!origin_is_allowed(
            "http://localhost:5173",
            Some("burl.prod.example"),
            &allow,
            false
        ));
    }
}
