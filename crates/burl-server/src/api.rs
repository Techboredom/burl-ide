use crate::audit;
use crate::auth::{
    build_clear_oidc_state_cookie, build_clear_session_cookie, build_oidc_state_cookie,
    build_session_cookie, extract_cookie, generate_pat, generate_random_token, hash_token,
    is_https_request, record_control_audit, PresenceGuard, PresenceTracker, OIDC_STATE_COOKIE_NAME,
    SESSION_COOKIE_NAME,
};
use crate::forge::{self, ForgeRemoteInfo, ForgeService, UpsertForgeIntegrationRequest};
use crate::lsp;
use crate::manager::{JobManager, WorkspaceTarget};
use crate::metrics::{Metrics, WsKind};
use crate::oidc::OidcService;
use crate::pipelines::{
    ApprovePipelineStepRequest, PipelineManager, TriggerPipelineRunRequest, UpsertPipelineRequest,
};
use crate::preview::{self, PreviewPolicy, ProxyContext};
use crate::pty::{PtyManager, PtySession};
use crate::ratelimit::IpRateLimiter;
use crate::repos::{self, CloneRepoRequest};
use crate::settings::{
    SettingsService, UpsertGitCredentialRequest, UpsertModelProviderRequest,
    UpsertKnowledgeSourceRequest, UpsertMcpServerRequest, UpsertPolicyRuleRequest,
    UpsertRuntimeConfigRequest, UpsertRuntimePluginRequest, WriteCliConfigRequest,
};
use crate::webpush::WebPushService;
use crate::workspace::{
    self, GitAuthor, GitCheckoutRequest, GitCommitRequest, GitCreatePrRequest, GitDiscardRequest,
    GitPathRequest, MkdirRequest, RenamePathRequest, WriteFileRequest,
};
use axum::extract::connect_info::ConnectInfo;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::body::Bytes;
use axum::extract::{Extension, FromRequestParts, Path, Query, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{any, delete, get, patch, post, put};
use axum::{Json, Router};
use burl_core::{
    constant_time_eq, starter_pipeline_templates, starter_runtime_plugins, ActorContext, AgentKind,
    ApprovalDecisionRequest, AuditQueryFilter, AuthMethod, BurlError, ComparisonDetail,
    CreateComparisonRequest, CreateJobRequest, DashboardEvent, Job, JobEvent, JobVisibility,
    CreatePushSubscriptionRequest, NoticeLevel, PipelineTriggerKind, PresenceParticipant,
    PromoteWinnerRequest, PushSubscriptionsResponse, RemoteTerminal,
    ResumeJobRequest, RewindJobRequest, Role, SessionRecord, SpendLimitsConfig, SteerJobRequest,
    UsageAnalyticsResponse, User,
    UserJobTemplate,
};
use burl_store::{UsageAnalyticsFilter, LATEST_SCHEMA_VERSION};
use chrono::{Duration as ChronoDuration, Utc};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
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
    pub oidc: Option<Arc<OidcService>>,
    pub presence: PresenceTracker,
    pub public_url: Option<String>,
    pub session_ttl_secs: i64,
    pub default_user_role: Role,
    pub pipelines: Arc<PipelineManager>,
    pub forge: Arc<ForgeService>,
    pub preview_policy: PreviewPolicy,
    pub preview_client: reqwest::Client,
    pub webpush: Arc<WebPushService>,
}

impl AppState {
    pub fn auth_required(&self) -> bool {
        self.auth_token.is_some() || self.trusted_auth_header.is_some() || self.oidc.is_some()
    }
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
    let auth_public = Router::new()
        .route("/auth/oidc/login", get(oidc_login))
        .route("/auth/oidc/callback", get(oidc_callback))
        .route("/auth/token-login", post(token_login))
        .route("/auth/logout", post(logout))
        .route("/webhooks/pipelines/{id}", post(trigger_pipeline_webhook))
        .route("/webhooks/forge/{id}", post(trigger_forge_webhook))
        .route("/worker/jobs/{id}/bridge", get(worker_bridge_ws))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            rate_limit_middleware,
        ));

    let protected = Router::new()
        .route("/info", get(server_info))
        .route("/me", get(get_me))
        .route("/me/tokens", get(list_my_tokens).post(create_my_token))
        .route("/me/tokens/{id}", delete(revoke_my_token))
        .route(
            "/me/templates",
            get(list_my_templates).post(upsert_my_template),
        )
        .route("/me/templates/{id}", delete(delete_my_template))
        .route(
            "/me/push-subscriptions",
            get(list_my_push_subscriptions).post(upsert_my_push_subscription),
        )
        .route(
            "/me/push-subscriptions/test",
            post(test_my_push_subscriptions),
        )
        .route(
            "/me/push-subscriptions/{id}",
            delete(delete_my_push_subscription),
        )
        .route("/users", get(list_users).post(create_user))
        .route("/users/{id}/role", patch(update_user_role))
        .route("/audit/events", get(list_control_plane_audit_events))
        .route("/notifications/test", post(test_notifications))
        .route("/agents", get(list_agents))
        .route("/jobs", get(list_jobs).post(create_job))
        .route("/jobs/{id}", get(get_job).delete(delete_job))
        .route("/jobs/{id}/presence", get(get_job_presence))
        .route("/jobs/{id}/cancel", post(cancel_job))
        .route("/jobs/{id}/retry", post(retry_job))
        .route("/jobs/{id}/resume", post(resume_job))
        .route("/jobs/{id}/checkpoints", get(list_job_checkpoints))
        .route("/jobs/{id}/rewind", post(rewind_job))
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
        .route("/jobs/{id}/git/forge", get(git_forge_info))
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
            "/settings/runtime-plugins",
            get(list_runtime_plugins).post(upsert_runtime_plugin),
        )
        .route("/settings/runtime-plugins/{id}", delete(delete_runtime_plugin))
        .route(
            "/settings/runtime-plugins/{id}/test",
            post(test_runtime_plugin),
        )
        .route(
            "/settings/cli-config/{tool}",
            get(read_cli_config).put(write_cli_config),
        )
        .route("/settings/cli-config/{tool}/sync", post(sync_cli_config))
        .route("/settings/policies", get(list_policies).post(upsert_policy))
        .route("/settings/policies/reset", post(reset_policies))
        .route("/settings/policies/{id}", delete(delete_policy))
        .route(
            "/settings/mcp-servers",
            get(list_mcp_servers).post(upsert_mcp_server),
        )
        .route("/settings/mcp-servers/{id}", delete(delete_mcp_server))
        .route("/settings/mcp-servers/{id}/test", post(test_mcp_server))
        .route(
            "/settings/knowledge-sources",
            get(list_knowledge_sources).post(upsert_knowledge_source),
        )
        .route(
            "/settings/knowledge-sources/{id}",
            delete(delete_knowledge_source),
        )
        .route(
            "/settings/knowledge-sources/{id}/test",
            post(test_knowledge_source),
        )
        .route(
            "/forge/integrations",
            get(list_forge_integrations).post(upsert_forge_integration),
        )
        .route("/forge/integrations/{id}", delete(delete_forge_integration))
        .route(
            "/forge/integrations/{id}/rotate",
            post(rotate_forge_integration_secret),
        )
        .route("/pipelines/templates", get(list_pipeline_templates))
        .route("/pipelines/import", post(import_repo_pipelines))
        .route("/pipelines", get(list_pipelines).post(create_pipeline))
        .route(
            "/pipelines/{id}",
            get(get_pipeline).put(update_pipeline).delete(delete_pipeline),
        )
        .route(
            "/pipelines/{id}/webhook/rotate",
            post(rotate_pipeline_webhook),
        )
        .route(
            "/pipelines/{id}/runs",
            get(list_runs_for_pipeline).post(trigger_pipeline_run),
        )
        .route("/pipeline-runs", get(list_all_pipeline_runs))
        .route("/pipeline-runs/{run_id}", get(get_pipeline_run_detail))
        .route("/pipeline-runs/{run_id}/cancel", post(cancel_pipeline_run))
        .route(
            "/pipeline-runs/{run_id}/steps/{step_key}/approve",
            post(approve_pipeline_step),
        )
        .route(
            "/pipeline-runs/{run_id}/artifacts",
            get(list_pipeline_run_artifacts),
        )
        .route(
            "/artifacts/{artifact_id}/download",
            get(download_pipeline_artifact),
        )
        .route("/jobs/{id}/ports", get(list_job_ports))
        .route("/jobs/{id}/preview/{port}", any(preview_proxy_root))
        .route("/jobs/{id}/preview/{port}/{*path}", any(preview_proxy_path))
        .route("/jobs/{id}/lsp/status", get(get_job_lsp_status))
        .route("/jobs/{id}/lsp/{language}", get(job_lsp_ws))
        .route("/comparisons", get(list_comparisons).post(create_comparison))
        .route(
            "/comparisons/{id}",
            get(get_comparison).delete(delete_comparison),
        )
        .route(
            "/comparisons/{id}/promote",
            post(promote_comparison_winner),
        )
        .route("/analytics/usage", get(get_usage_analytics))
        .route("/analytics/usage/export", get(export_usage_analytics_csv))
        .route(
            "/settings/spend-limits",
            get(get_spend_limits).put(update_spend_limits),
        )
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
        .merge(auth_public)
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
/// configured (neither Bearer token, trusted proxy auth header, nor OIDC SSO).
fn should_enforce_loopback_host_guard(
    is_loopback_bind: bool,
    has_auth_token: bool,
    has_trusted_auth_header: bool,
    has_oidc: bool,
) -> bool {
    is_loopback_bind && !has_auth_token && !has_trusted_auth_header && !has_oidc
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
    is_loopback_bind && is_loopback_authority(authority)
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
        state.oidc.is_some(),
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

    // 4. Preview iframe isolation: prevent code running inside a job's live preview iframe
    // from calling Burl's control-plane APIs or another job's preview proxy.
    if let Some(ref_prefix) = preview::extract_preview_referer_prefix(req.headers()) {
        let nested_prefix = ref_prefix.strip_prefix("/api/v1").unwrap_or(&ref_prefix);
        let req_path = req.uri().path();
        let in_same_job_preview =
            req_path.starts_with(nested_prefix) || req_path.starts_with(&ref_prefix);
        if !in_same_job_preview {
            warn!(
                referer_prefix = %ref_prefix,
                path = %req_path,
                "blocked control-plane API access originating from preview iframe"
            );
            return (
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({
                    "error": "forbidden: preview iframe cannot access control-plane APIs"
                })),
            )
                .into_response();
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
            let client_ip = state
                .rate_limiter
                .extract_client_ip(ci.0.ip(), req.headers());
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

fn extract_bearer_or_ws_token(req: &Request) -> Option<String> {
    if let Some(tok) = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        return Some(tok.to_string());
    }

    // Legacy / CLI fallback: allow `?token=<secret>` only on WebSocket upgrade handshakes
    // (browser sessions authenticate via `HttpOnly` `burl_session` cookies automatically).
    if is_websocket_upgrade(req) {
        if let Some(q) = req.uri().query() {
            for pair in q.split('&') {
                if let Some((k, v)) = pair.split_once('=') {
                    if k == "token" && !v.trim().is_empty() {
                        return Some(v.trim().to_string());
                    }
                }
            }
        }
    }

    None
}

fn extract_client_ip(
    state: &AppState,
    headers: &HeaderMap,
    peer: Option<SocketAddr>,
) -> Option<String> {
    peer.map(|addr| {
        state
            .rate_limiter
            .extract_client_ip(addr.ip(), headers)
            .to_string()
    })
}

async fn resolve_bearer_actor(state: &AppState, raw_token: &str) -> Option<ActorContext> {
    let store = state.manager.store();

    // 1. Personal Access Token (`burl_pat_...` or any stored PAT hash)
    let token_hash = hash_token(raw_token);
    if let Ok(Some((_pat, user))) = store.resolve_api_token_by_hash(&token_hash).await {
        if !user.disabled {
            return Some(ActorContext::from_user(&user, AuthMethod::ApiToken));
        }
        return None;
    }

    // 2. Static server admin token (`--token` / `BURL_TOKEN`)
    if let Some(expected) = state.auth_token.as_deref() {
        if constant_time_eq(raw_token.as_bytes(), expected.as_bytes()) {
            let actor = match store
                .ensure_local_user("admin", "Admin", None, Role::Admin)
                .await
            {
                Ok(u) if !u.disabled => ActorContext::from_user(&u, AuthMethod::StaticToken),
                _ => ActorContext::synthetic_admin(AuthMethod::StaticToken),
            };
            return Some(actor);
        }
    }

    None
}

async fn auth_middleware(State(state): State<AppState>, mut req: Request, next: Next) -> Response {
    let store = state.manager.store();
    let mut resolved: Option<ActorContext> = None;

    // 1. Session cookie (`burl_session`, HttpOnly)
    if let Some(cookie_tok) = extract_cookie(req.headers(), SESSION_COOKIE_NAME) {
        let hash = hash_token(&cookie_tok);
        if let Ok(Some((_session, user))) = store.resolve_session_by_hash(&hash).await {
            if !user.disabled {
                resolved = Some(ActorContext::from_user(&user, AuthMethod::SessionCookie));
            }
        }
    }

    // 2. Explicit Bearer token / WS `?token=` (PAT or static `--token`)
    if resolved.is_none() {
        if let Some(raw_token) = extract_bearer_or_ws_token(&req) {
            if let Some(actor) = resolve_bearer_actor(&state, &raw_token).await {
                resolved = Some(actor);
            } else {
                // If the caller explicitly presented a Bearer token and it is invalid/revoked/disabled,
                // reject immediately rather than falling back to loopback admin.
                return (
                    StatusCode::UNAUTHORIZED,
                    Json(serde_json::json!({ "error": "unauthorized: invalid or revoked token" })),
                )
                    .into_response();
            }
        }
    }

    // 3. Trusted reverse-proxy identity header (ONLY honored from explicitly trusted proxy IPs)
    if resolved.is_none() {
        if let Some(trusted_header) = state.trusted_auth_header.as_deref() {
            let peer_trusted = req
                .extensions()
                .get::<ConnectInfo<SocketAddr>>()
                .is_some_and(|ci| state.trusted_proxy_ips.contains(&ci.0.ip()));

            if peer_trusted {
                if let Some(raw_ident) = req
                    .headers()
                    .get(trusted_header)
                    .and_then(|v| v.to_str().ok())
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                {
                    let username = raw_ident.to_ascii_lowercase();
                    let email = if raw_ident.contains('@') {
                        Some(raw_ident)
                    } else {
                        None
                    };
                    let display_name = raw_ident
                        .split('@')
                        .next()
                        .filter(|s| !s.is_empty())
                        .unwrap_or(raw_ident);
                    let default_role = match store.list_users().await {
                        Ok(users) if users.is_empty() => Role::Admin,
                        _ => state.default_user_role,
                    };
                    match store
                        .ensure_local_user(&username, display_name, email, default_role)
                        .await
                    {
                        Ok(user) if !user.disabled => {
                            resolved =
                                Some(ActorContext::from_user(&user, AuthMethod::TrustedProxy));
                        }
                        Ok(_) => {
                            return (
                                StatusCode::FORBIDDEN,
                                Json(serde_json::json!({ "error": "account is disabled" })),
                            )
                                .into_response();
                        }
                        Err(e) => {
                            warn!(error = %e, "failed to provision trusted-proxy user");
                        }
                    }
                }
            }
        }
    }

    // 4. Zero-config loopback single-user mode (no auth flags configured)
    if resolved.is_none() && !state.auth_required() {
        let actor = match store
            .ensure_local_user("local", "Local Admin", None, Role::Admin)
            .await
        {
            Ok(u) if !u.disabled => ActorContext::from_user(&u, AuthMethod::Loopback),
            _ => ActorContext::synthetic_admin(AuthMethod::Loopback),
        };
        resolved = Some(actor);
    }

    let Some(actor) = resolved else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "unauthorized" })),
        )
            .into_response();
    };

    req.extensions_mut().insert(actor);
    next.run(req).await
}

// ---------------------------------------------------------------------------
// RBAC & Ownership Helpers
// ---------------------------------------------------------------------------

fn actor_git_author(actor: &ActorContext) -> GitAuthor {
    let email = actor
        .email
        .clone()
        .filter(|e| !e.trim().is_empty())
        .unwrap_or_else(|| format!("{}@burl.local", actor.username));
    GitAuthor {
        name: actor.display_name.clone(),
        email,
    }
}

fn require_create_jobs(actor: &ActorContext) -> Result<(), ApiError> {
    if actor.role.can_create_jobs() {
        Ok(())
    } else {
        Err(ApiError(BurlError::Forbidden(format!(
            "role '{}' cannot create jobs",
            actor.role
        ))))
    }
}

fn require_system_admin(actor: &ActorContext) -> Result<(), ApiError> {
    if actor.role.can_manage_system() {
        Ok(())
    } else {
        Err(ApiError(BurlError::Forbidden(format!(
            "role '{}' cannot manage team settings or view control-plane audit logs",
            actor.role
        ))))
    }
}

fn require_user_admin(actor: &ActorContext) -> Result<(), ApiError> {
    if actor.role.can_manage_users() {
        Ok(())
    } else {
        Err(ApiError(BurlError::Forbidden(format!(
            "role '{}' cannot manage users or RBAC role assignments (Admin required)",
            actor.role
        ))))
    }
}

fn actor_can_view_job(actor: &ActorContext, job: &Job) -> bool {
    actor
        .role
        .can_view_job(job.visibility, actor.owns_job(job.created_by))
}

async fn load_job_for_view(
    state: &AppState,
    actor: &ActorContext,
    id: Uuid,
) -> Result<Job, ApiError> {
    let job = state
        .manager
        .store()
        .get_job(id)
        .await?
        .ok_or(BurlError::JobNotFound(id))?;
    if !actor_can_view_job(actor, &job) {
        return Err(ApiError(BurlError::Forbidden(
            "you do not have permission to view this private job".to_string(),
        )));
    }
    Ok(job)
}

async fn load_job_for_write(
    state: &AppState,
    actor: &ActorContext,
    id: Uuid,
) -> Result<Job, ApiError> {
    let job = load_job_for_view(state, actor, id).await?;
    let is_owner = actor.owns_job(job.created_by);
    if !actor.role.can_write_job(is_owner) {
        return Err(ApiError(BurlError::Forbidden(format!(
            "role '{}' cannot modify this job or workspace",
            actor.role
        ))));
    }
    Ok(job)
}

async fn load_job_for_approve_or_halt(
    state: &AppState,
    actor: &ActorContext,
    id: Uuid,
) -> Result<Job, ApiError> {
    let job = load_job_for_view(state, actor, id).await?;
    let is_owner = actor.owns_job(job.created_by);
    if !actor.role.can_approve_or_halt_job(job.visibility, is_owner) {
        return Err(ApiError(BurlError::Forbidden(format!(
            "role '{}' cannot approve, pause, or cancel this job",
            actor.role
        ))));
    }
    Ok(job)
}

// ---------------------------------------------------------------------------
// Phase 9A / 9C: OIDC SSO, Session Cookie Login & Logout
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default)]
struct OidcLoginQuery {
    return_to: Option<String>,
}

fn sanitize_return_to(raw: Option<&str>) -> String {
    let Some(s) = raw.map(str::trim) else {
        return "/".to_string();
    };
    if s.starts_with('/') && !s.starts_with("//") && !s.contains('\\') {
        s.to_string()
    } else {
        "/".to_string()
    }
}

fn compute_oidc_redirect_uri(state: &AppState, headers: &HeaderMap) -> Result<String, ApiError> {
    if let Some(oidc) = &state.oidc {
        if let Some(explicit) = oidc
            .config()
            .redirect_url
            .as_deref()
            .filter(|s| !s.is_empty())
        {
            return Ok(explicit.to_string());
        }
    }
    if let Some(pub_url) = state.public_url.as_deref().filter(|s| !s.is_empty()) {
        return Ok(format!(
            "{}/api/v1/auth/oidc/callback",
            pub_url.trim_end_matches('/')
        ));
    }
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .ok_or_else(|| {
            ApiError(BurlError::InvalidRequest(
                "cannot infer OIDC redirect_uri without Host header or --oidc-redirect-url"
                    .to_string(),
            ))
        })?;
    let scheme = if is_https_request(headers, state.public_url.as_deref()) {
        "https"
    } else {
        "http"
    };
    Ok(format!("{scheme}://{host}/api/v1/auth/oidc/callback"))
}

async fn oidc_login(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<OidcLoginQuery>,
) -> Result<Response, ApiError> {
    let Some(oidc) = &state.oidc else {
        return Err(ApiError(BurlError::InvalidRequest(
            "OIDC SSO is not configured on this server".to_string(),
        )));
    };
    let redirect_uri = compute_oidc_redirect_uri(&state, &headers)?;
    let return_to = sanitize_return_to(query.return_to.as_deref());
    let (authorize_url, state_token) = oidc.start_login(redirect_uri, Some(return_to)).await?;
    let secure = is_https_request(&headers, state.public_url.as_deref());
    let cookie = build_oidc_state_cookie(&state_token, secure);

    let mut resp = Redirect::temporary(&authorize_url).into_response();
    if let Ok(val) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().append(header::SET_COOKIE, val);
    }
    Ok(resp)
}

#[derive(Deserialize, Default)]
struct OidcCallbackQuery {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

async fn oidc_callback(
    State(state): State<AppState>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Query(query): Query<OidcCallbackQuery>,
) -> Result<Response, ApiError> {
    let Some(oidc) = &state.oidc else {
        return Err(ApiError(BurlError::InvalidRequest(
            "OIDC SSO is not configured on this server".to_string(),
        )));
    };
    let secure = is_https_request(&headers, state.public_url.as_deref());
    let ip = extract_client_ip(&state, &headers, Some(peer));

    if let Some(err) = query.error.as_deref().filter(|s| !s.is_empty()) {
        let desc = query.error_description.as_deref().unwrap_or(err);
        warn!(error = %err, description = %desc, "OIDC provider returned auth error");
        let mut resp = Redirect::temporary("/?auth_error=oidc_denied").into_response();
        if let Ok(val) = HeaderValue::from_str(&build_clear_oidc_state_cookie(secure)) {
            resp.headers_mut().append(header::SET_COOKIE, val);
        }
        return Ok(resp);
    }

    let code = query.code.as_deref().unwrap_or("").trim();
    let state_param = query.state.as_deref().unwrap_or("").trim();
    if code.is_empty() || state_param.is_empty() {
        return Err(ApiError(BurlError::Unauthorized(
            "missing OIDC code or state parameter".to_string(),
        )));
    }

    let state_cookie = extract_cookie(&headers, OIDC_STATE_COOKIE_NAME);
    let (claims, return_to) = oidc
        .complete_callback(code, state_param, state_cookie.as_deref())
        .await?;

    let store = state.manager.store();
    let user = store
        .upsert_oidc_user(
            &claims.issuer,
            &claims.subject,
            &claims.username,
            &claims.display_name,
            claims.email.as_deref(),
            claims.avatar_url.as_deref(),
            claims.mapped_role,
            oidc.config().default_role,
        )
        .await?;

    if user.disabled {
        return Err(ApiError(BurlError::Forbidden(
            "your account has been disabled by an administrator".to_string(),
        )));
    }

    let session_tok = create_browser_session(&state, user.id, &headers, ip.clone()).await?;

    let actor = ActorContext::from_user(&user, AuthMethod::SessionCookie);
    record_control_audit(
        store,
        Some(&actor),
        "auth.oidc_login",
        Some("user"),
        Some(&user.id.to_string()),
        format!(
            "OIDC login via {} ({}, role={})",
            oidc.config().provider_name,
            user.username,
            user.role
        ),
        serde_json::json!({
            "issuer": claims.issuer,
            "groups": claims.groups,
            "role": user.role,
        }),
        ip,
    )
    .await;

    let target = sanitize_return_to(return_to.as_deref());
    let mut resp = Redirect::temporary(&target).into_response();
    if let Ok(val) = HeaderValue::from_str(&build_session_cookie(
        &session_tok,
        state.session_ttl_secs,
        secure,
    )) {
        resp.headers_mut().append(header::SET_COOKIE, val);
    }
    if let Ok(val) = HeaderValue::from_str(&build_clear_oidc_state_cookie(secure)) {
        resp.headers_mut().append(header::SET_COOKIE, val);
    }
    Ok(resp)
}

async fn create_browser_session(
    state: &AppState,
    user_id: Uuid,
    headers: &HeaderMap,
    ip_address: Option<String>,
) -> Result<String, ApiError> {
    let session_tok = generate_random_token(32)?;
    let now = Utc::now();
    let session = SessionRecord {
        id: Uuid::new_v4(),
        user_id,
        token_hash: hash_token(&session_tok),
        created_at: now,
        expires_at: now + ChronoDuration::seconds(state.session_ttl_secs),
        last_seen_at: now,
        user_agent: headers
            .get(header::USER_AGENT)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.chars().take(240).collect()),
        ip_address,
    };
    state.manager.store().create_session(&session).await?;
    Ok(session_tok)
}

#[derive(Deserialize)]
struct TokenLoginRequest {
    token: String,
}

async fn token_login(
    State(state): State<AppState>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(req): Json<TokenLoginRequest>,
) -> Result<Response, ApiError> {
    let raw = req.token.trim();
    if raw.is_empty() {
        return Err(ApiError(BurlError::Unauthorized(
            "token cannot be empty".to_string(),
        )));
    }
    let ip = extract_client_ip(&state, &headers, Some(peer));
    let Some(actor) = resolve_bearer_actor(&state, raw).await else {
        record_control_audit(
            state.manager.store(),
            None,
            "auth.token_login_failed",
            None,
            None,
            "Failed token login attempt",
            serde_json::json!({}),
            ip,
        )
        .await;
        return Err(ApiError(BurlError::Unauthorized(
            "invalid or revoked token".to_string(),
        )));
    };

    let Some(user_id) = actor.user_id else {
        return Err(ApiError(BurlError::Unauthorized(
            "token does not map to a persisted user".to_string(),
        )));
    };

    let session_tok = create_browser_session(&state, user_id, &headers, ip.clone()).await?;

    let mut session_actor = actor.clone();
    session_actor.auth_method = AuthMethod::SessionCookie;

    record_control_audit(
        state.manager.store(),
        Some(&session_actor),
        "auth.token_login",
        Some("user"),
        Some(&user_id.to_string()),
        format!(
            "Browser session established via token for {}",
            session_actor.username
        ),
        serde_json::json!({ "role": session_actor.role }),
        ip,
    )
    .await;

    let secure = is_https_request(&headers, state.public_url.as_deref());
    let cookie = build_session_cookie(&session_tok, state.session_ttl_secs, secure);
    let mut resp = (
        StatusCode::OK,
        Json(serde_json::json!({ "user": session_actor })),
    )
        .into_response();
    if let Ok(val) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().append(header::SET_COOKIE, val);
    }
    Ok(resp)
}

async fn logout(
    State(state): State<AppState>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
) -> Response {
    let store = state.manager.store();
    let ip = extract_client_ip(&state, &headers, Some(peer));

    if let Some(cookie_tok) = extract_cookie(&headers, SESSION_COOKIE_NAME) {
        let hash = hash_token(&cookie_tok);
        if let Ok(Some((_session, user))) = store.resolve_session_by_hash(&hash).await {
            let actor = ActorContext::from_user(&user, AuthMethod::SessionCookie);
            record_control_audit(
                store,
                Some(&actor),
                "auth.logout",
                Some("user"),
                Some(&user.id.to_string()),
                format!("User {} signed out", user.username),
                serde_json::json!({}),
                ip,
            )
            .await;
        }
        let _ = store.delete_session_by_hash(&hash).await;
    }

    let secure = is_https_request(&headers, state.public_url.as_deref());
    let mut resp = (StatusCode::OK, Json(serde_json::json!({ "ok": true }))).into_response();
    if let Ok(val) = HeaderValue::from_str(&build_clear_session_cookie(secure)) {
        resp.headers_mut().append(header::SET_COOKIE, val);
    }
    resp
}

// ---------------------------------------------------------------------------
// Phase 9A / 9B: Self-Service Profile, PATs, Per-User Templates, Users & Audit
// ---------------------------------------------------------------------------

async fn get_me(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
) -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "user": actor,
        "permissions": {
            "can_create_jobs": actor.role.can_create_jobs(),
            "can_manage_system": actor.role.can_manage_system(),
            "can_manage_users": actor.role.can_manage_users(),
        },
        "auth_required": state.auth_required(),
        "oidc_enabled": state.oidc.is_some(),
        "oidc_provider_name": state.oidc.as_ref().map(|o| o.config().provider_name.as_str()),
    }))
}

async fn list_my_tokens(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let Some(user_id) = actor.user_id else {
        return Ok(Json(serde_json::json!({ "tokens": [] })));
    };
    let tokens = state.manager.store().list_user_api_tokens(user_id).await?;
    Ok(Json(serde_json::json!({ "tokens": tokens })))
}

#[derive(Deserialize)]
struct CreatePatRequest {
    name: String,
    #[serde(default)]
    scopes: Vec<String>,
    /// Optional lifetime in days (omit for non-expiring token).
    expires_in_days: Option<i64>,
}

async fn create_my_token(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(req): Json<CreatePatRequest>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let Some(user_id) = actor.user_id else {
        return Err(ApiError(BurlError::InvalidState(
            "current identity is not backed by a persisted user account".to_string(),
        )));
    };
    let name = req.name.trim();
    if name.is_empty() {
        return Err(ApiError(BurlError::InvalidRequest(
            "token name cannot be empty".to_string(),
        )));
    }
    let expires_at = match req.expires_in_days {
        Some(days) if days <= 0 => {
            return Err(ApiError(BurlError::InvalidRequest(
                "expires_in_days must be greater than zero".to_string(),
            )));
        }
        Some(days) => Some(Utc::now() + ChronoDuration::days(days.min(3650))),
        None => None,
    };

    let (plaintext, prefix, token_hash) = generate_pat()?;
    let id = Uuid::new_v4();
    let scopes = if req.scopes.is_empty() {
        vec!["*".to_string()]
    } else {
        req.scopes
    };

    let token = state
        .manager
        .store()
        .create_api_token(id, user_id, name, &prefix, &token_hash, &scopes, expires_at)
        .await?;

    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "token.created",
        Some("api_token"),
        Some(&id.to_string()),
        format!("Created Personal Access Token '{name}' ({prefix}…)"),
        serde_json::json!({ "prefix": prefix, "expires_at": expires_at }),
        ip,
    )
    .await;

    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({
            "token": token,
            "plaintext": plaintext,
        })),
    ))
}

async fn revoke_my_token(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    let owner_filter = if actor.role.can_manage_users() {
        None
    } else {
        Some(actor.user_id.ok_or_else(|| {
            BurlError::Forbidden("cannot revoke token without persisted user identity".to_string())
        })?)
    };
    let revoked = state
        .manager
        .store()
        .revoke_api_token(id, owner_filter)
        .await?;
    if !revoked {
        return Err(ApiError(BurlError::InvalidRequest(
            "token not found or already revoked".to_string(),
        )));
    }
    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "token.revoked",
        Some("api_token"),
        Some(&id.to_string()),
        format!("Revoked Personal Access Token {id}"),
        serde_json::json!({}),
        ip,
    )
    .await;
    Ok(StatusCode::NO_CONTENT)
}

async fn list_my_templates(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let Some(user_id) = actor.user_id else {
        return Ok(Json(serde_json::json!({ "templates": [] })));
    };
    let templates = state.manager.store().list_user_templates(user_id).await?;
    Ok(Json(serde_json::json!({ "templates": templates })))
}

fn default_template_agent() -> AgentKind {
    AgentKind::ClaudeCode
}

#[derive(Deserialize)]
struct UpsertTemplateRequest {
    id: Option<String>,
    name: String,
    description: Option<String>,
    #[serde(default = "default_template_agent")]
    agent: AgentKind,
    prompt: String,
    model: Option<String>,
    #[serde(default)]
    require_approval: bool,
    max_turns: Option<u32>,
    max_cost_usd: Option<f64>,
    #[serde(default)]
    visibility: JobVisibility,
}

async fn upsert_my_template(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Json(req): Json<UpsertTemplateRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let Some(user_id) = actor.user_id else {
        return Err(ApiError(BurlError::InvalidState(
            "templates require a persisted user account".to_string(),
        )));
    };
    let name = req.name.trim().to_string();
    if name.is_empty() {
        return Err(ApiError(BurlError::InvalidRequest(
            "template name cannot be empty".to_string(),
        )));
    }
    let id = req
        .id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    let now = Utc::now();
    let tpl = UserJobTemplate {
        id,
        user_id,
        name,
        description: req
            .description
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string),
        agent: req.agent,
        prompt: req.prompt,
        model: req
            .model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string),
        require_approval: req.require_approval,
        max_turns: req.max_turns,
        max_cost_usd: req.max_cost_usd,
        visibility: req.visibility,
        created_at: now,
        updated_at: now,
    };
    let saved = state.manager.store().upsert_user_template(&tpl).await?;
    Ok(Json(serde_json::json!({ "template": saved })))
}

async fn delete_my_template(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let Some(user_id) = actor.user_id else {
        return Err(ApiError(BurlError::InvalidState(
            "templates require a persisted user account".to_string(),
        )));
    };
    state
        .manager
        .store()
        .delete_user_template(user_id, &id)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn list_users(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_system_admin(&actor)?;
    let users = state.manager.store().list_users().await?;
    Ok(Json(serde_json::json!({ "users": users })))
}

#[derive(Deserialize)]
struct CreateUserRequest {
    username: String,
    display_name: Option<String>,
    email: Option<String>,
    #[serde(default = "default_developer_role")]
    role: Role,
    /// When true, immediately mint a one-time Personal Access Token for the new user.
    #[serde(default)]
    create_pat: bool,
    pat_name: Option<String>,
}

fn default_developer_role() -> Role {
    Role::Developer
}

async fn create_user(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(req): Json<CreateUserRequest>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    require_user_admin(&actor)?;
    let username = req.username.trim().to_ascii_lowercase();
    if username.is_empty() || username.contains(char::is_whitespace) {
        return Err(ApiError(BurlError::InvalidRequest(
            "username must be non-empty and contain no whitespace".to_string(),
        )));
    }
    let store = state.manager.store();
    if store.get_user_by_username(&username).await?.is_some() {
        return Err(ApiError(BurlError::InvalidState(format!(
            "user '{username}' already exists"
        ))));
    }
    let display_name = req
        .display_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&username)
        .to_string();
    let user = User {
        id: Uuid::new_v4(),
        username: username.clone(),
        display_name,
        email: req
            .email
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string),
        avatar_url: None,
        role: req.role,
        oidc_subject: None,
        oidc_issuer: None,
        disabled: false,
        created_at: Utc::now(),
        last_login_at: None,
    };
    store.create_user(&user).await?;

    let mut pat_payload = serde_json::Value::Null;
    if req.create_pat {
        let (plaintext, prefix, token_hash) = generate_pat()?;
        let pat_name = req
            .pat_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Initial PAT");
        let pat = store
            .create_api_token(
                Uuid::new_v4(),
                user.id,
                pat_name,
                &prefix,
                &token_hash,
                &["*".to_string()],
                None,
            )
            .await?;
        pat_payload = serde_json::json!({
            "token": pat,
            "plaintext": plaintext,
        });
    }

    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        store,
        Some(&actor),
        "user.created",
        Some("user"),
        Some(&user.id.to_string()),
        format!("Created user '{}' with role '{}'", user.username, user.role),
        serde_json::json!({
            "username": user.username,
            "role": user.role,
            "created_pat": req.create_pat,
        }),
        ip,
    )
    .await;

    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({
            "user": user,
            "pat": pat_payload,
        })),
    ))
}

#[derive(Deserialize)]
struct UpdateUserRoleRequest {
    role: Option<Role>,
    disabled: Option<bool>,
}

async fn update_user_role(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(id): Path<Uuid>,
    Json(req): Json<UpdateUserRoleRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_user_admin(&actor)?;
    let store = state.manager.store();
    let existing = store
        .get_user(id)
        .await?
        .ok_or_else(|| BurlError::InvalidRequest(format!("user {id} not found")))?;

    // Guard against removing or disabling the last active Admin account
    let demoting_admin = existing.role == Role::Admin
        && (req.role.is_some_and(|r| r != Role::Admin) || req.disabled == Some(true));
    if demoting_admin {
        let active_admins = store
            .list_users()
            .await?
            .into_iter()
            .filter(|u| u.role == Role::Admin && !u.disabled)
            .count();
        if active_admins <= 1 {
            return Err(ApiError(BurlError::InvalidState(
                "cannot demote or disable the last active Admin user".to_string(),
            )));
        }
    }

    let updated = store
        .update_user_role_and_status(id, req.role, req.disabled)
        .await?;
    if updated.disabled {
        let _ = store.delete_user_sessions(id).await;
    }

    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        store,
        Some(&actor),
        "user.updated",
        Some("user"),
        Some(&id.to_string()),
        format!(
            "Updated user '{}' (role={}, disabled={})",
            updated.username, updated.role, updated.disabled
        ),
        serde_json::json!({
            "previous_role": existing.role,
            "new_role": updated.role,
            "disabled": updated.disabled,
        }),
        ip,
    )
    .await;

    Ok(Json(serde_json::json!({ "user": updated })))
}

#[derive(Deserialize, Default)]
struct ControlAuditQuery {
    action: Option<String>,
    actor: Option<String>,
    limit: Option<i64>,
}

async fn list_control_plane_audit_events(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Query(query): Query<ControlAuditQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_system_admin(&actor)?;
    let action = query
        .action
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let actor_filter = query
        .actor
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let limit = query.limit.unwrap_or(200).clamp(1, 1000);
    let events = state
        .manager
        .store()
        .list_audit_events(action, actor_filter, limit)
        .await?;
    Ok(Json(serde_json::json!({ "events": events })))
}

// ---------------------------------------------------------------------------
// Health, Metrics & Server Info
// ---------------------------------------------------------------------------

#[derive(Serialize)]
struct HealthResponse {
    status: &'static str,
    version: &'static str,
    auth_required: bool,
    oidc_enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    oidc_provider_name: Option<String>,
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
            auth_required: state.auth_required(),
            oidc_enabled: state.oidc.is_some(),
            oidc_provider_name: state
                .oidc
                .as_ref()
                .map(|o| o.config().provider_name.clone()),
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
    multi_user: bool,
    oidc_enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    oidc_provider_name: Option<String>,
    artifact_storage_kind: &'static str,
    preview_enabled: bool,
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
        multi_user: true,
        oidc_enabled: state.oidc.is_some(),
        oidc_provider_name: state
            .oidc
            .as_ref()
            .map(|o| o.config().provider_name.clone()),
        artifact_storage_kind: state.pipelines.artifacts().storage_kind().as_str(),
        preview_enabled: state.preview_policy.enabled,
    })
}

async fn test_notifications(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_system_admin(&actor)?;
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
    let native_routing = state.settings.resolve_native_routing(None).await;

    for preset in &mut presets {
        if preset.kind == AgentKind::Native {
            if let Some(ref rt) = native_routing {
                preset.available = true;
                let mut label = format!("{:?} · {}", rt.primary.provider, rt.primary.model);
                if !rt.fallbacks.is_empty() {
                    label.push_str(&format!(" (+{} fallback)", rt.fallbacks.len()));
                }
                if let Some(ref fast) = rt.fast_provider {
                    label.push_str(&format!(" · fast: {}", fast.model));
                }
                preset.resolved_binary = Some(label);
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

    for (plugin_def, source) in state.settings.list_enabled_runtime_plugin_defs().await {
        presets.push(burl_agent::plugin::plugin_to_preset_info(
            &plugin_def,
            &source,
        ));
    }

    Json(serde_json::json!({
        "agents": presets,
    }))
}

// ---------------------------------------------------------------------------
// Jobs CRUD & Lifecycle (RBAC + Visibility + Attribution)
// ---------------------------------------------------------------------------

async fn list_jobs(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let jobs: Vec<Job> = state
        .manager
        .store()
        .list_jobs()
        .await?
        .into_iter()
        .filter(|j| actor_can_view_job(&actor, j))
        .collect();
    Ok(Json(serde_json::json!({ "jobs": jobs })))
}

async fn create_job(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(req): Json<CreateJobRequest>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    require_create_jobs(&actor)?;
    let job = state.manager.create_and_start_job(req, &actor).await?;
    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "job.created",
        Some("job"),
        Some(&job.id.to_string()),
        format!(
            "Created {} job '{}' ({})",
            match job.visibility {
                JobVisibility::Private => "private",
                JobVisibility::Shared => "shared",
            },
            job.title,
            job.agent
        ),
        serde_json::json!({ "agent": job.agent, "visibility": job.visibility }),
        ip,
    )
    .await;
    Ok((StatusCode::CREATED, Json(serde_json::json!({ "job": job }))))
}

async fn get_job(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let job = load_job_for_view(&state, &actor, id).await?;
    Ok(Json(serde_json::json!({ "job": job })))
}

async fn get_job_presence(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let _ = load_job_for_view(&state, &actor, id).await?;
    let participants = state.presence.list(id);
    Ok(Json(serde_json::json!({ "participants": participants })))
}

async fn cancel_job(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(id): Path<Uuid>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let _ = load_job_for_approve_or_halt(&state, &actor, id).await?;
    let job = state.manager.cancel_job(id).await?;
    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "job.cancelled",
        Some("job"),
        Some(&id.to_string()),
        format!("Cancelled job '{}'", job.title),
        serde_json::json!({}),
        ip,
    )
    .await;
    Ok(Json(serde_json::json!({ "job": job })))
}

async fn retry_job(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    require_create_jobs(&actor)?;
    let _ = load_job_for_view(&state, &actor, id).await?;
    let job = state.manager.retry_job(id, &actor).await?;
    Ok((StatusCode::CREATED, Json(serde_json::json!({ "job": job }))))
}

async fn resume_job(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
    req: Option<Json<ResumeJobRequest>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let _ = load_job_for_write(&state, &actor, id).await?;
    let body = req
        .map(|Json(r)| r)
        .unwrap_or(ResumeJobRequest { prompt: None });
    let job = state.manager.resume_job(id, body).await?;
    Ok(Json(serde_json::json!({ "job": job })))
}

async fn list_job_checkpoints(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let _ = load_job_for_view(&state, &actor, id).await?;
    let checkpoints = state.manager.list_turn_checkpoints(id).await?;
    Ok(Json(serde_json::json!({ "checkpoints": checkpoints })))
}

async fn rewind_job(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(id): Path<Uuid>,
    Json(req): Json<RewindJobRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let _ = load_job_for_write(&state, &actor, id).await?;
    let turn = req.turn;
    let restore_workspace = req.restore_workspace;
    let has_prompt = req
        .prompt
        .as_deref()
        .map(str::trim)
        .is_some_and(|s| !s.is_empty());
    let job = state.manager.rewind_job(id, req, &actor).await?;
    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "job.rewound",
        Some("job"),
        Some(&id.to_string()),
        format!("Rewound '{}' to Turn {turn}", job.title),
        serde_json::json!({
            "turn": turn,
            "restore_workspace": restore_workspace,
            "resumed_with_prompt": has_prompt,
        }),
        ip,
    )
    .await;
    Ok(Json(serde_json::json!({ "job": job })))
}

async fn pause_job(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let _ = load_job_for_approve_or_halt(&state, &actor, id).await?;
    let job = state.manager.pause_job(id).await?;
    Ok(Json(serde_json::json!({ "job": job })))
}

async fn unpause_job(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let _ = load_job_for_approve_or_halt(&state, &actor, id).await?;
    let job = state.manager.unpause_job(id).await?;
    Ok(Json(serde_json::json!({ "job": job })))
}

async fn steer_job(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(id): Path<Uuid>,
    Json(req): Json<SteerJobRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let _ = load_job_for_write(&state, &actor, id).await?;
    let preview: String = req.message.trim().chars().take(120).collect();
    let job = state.manager.steer_job(id, req, &actor).await?;
    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "job.steered",
        Some("job"),
        Some(&id.to_string()),
        format!("Injected steering note into '{}': {preview}", job.title),
        serde_json::json!({}),
        ip,
    )
    .await;
    Ok(Json(serde_json::json!({ "job": job })))
}

async fn resolve_approval(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path((id, request_id)): Path<(Uuid, String)>,
    Json(req): Json<ApprovalDecisionRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let _ = load_job_for_approve_or_halt(&state, &actor, id).await?;
    let approved = req.approved;
    let job = state
        .manager
        .resolve_approval(id, request_id.clone(), req, &actor)
        .await?;
    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "job.approval_resolved",
        Some("job"),
        Some(&id.to_string()),
        format!(
            "{} approval request '{}' on '{}'",
            if approved { "Approved" } else { "Denied" },
            request_id,
            job.title
        ),
        serde_json::json!({ "request_id": request_id, "approved": approved }),
        ip,
    )
    .await;
    Ok(Json(serde_json::json!({ "job": job })))
}

async fn delete_job(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    let job = load_job_for_write(&state, &actor, id).await?;
    state.manager.delete_job(id).await?;
    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "job.deleted",
        Some("job"),
        Some(&id.to_string()),
        format!("Deleted job '{}'", job.title),
        serde_json::json!({}),
        ip,
    )
    .await;
    Ok(StatusCode::NO_CONTENT)
}

// --- Workspace Files & Git Endpoints (Local, K8s Shared PVC, and K8s pods/exec) ---

fn workspace_exec<'a>(
    target: &'a WorkspaceTarget,
    state: &'a AppState,
) -> workspace::WorkspaceExec<'a> {
    match target {
        WorkspaceTarget::Local(ws) => workspace::WorkspaceExec::Local(ws),
        WorkspaceTarget::RemoteExec(job_id) => workspace::WorkspaceExec::Remote {
            runner: state.manager.runner().as_ref(),
            job_id: *job_id,
        },
    }
}

async fn resolve_target_git_auth(
    state: &AppState,
    target: &WorkspaceTarget,
    user_id: Option<Uuid>,
) -> Result<Option<crate::settings::GitAuthEnv>, ApiError> {
    let WorkspaceTarget::Local(ws) = target else {
        return Ok(None);
    };
    let origin = workspace::git_remote_origin_url(ws).await;
    Ok(state
        .settings
        .resolve_git_auth_for_user(origin.as_deref(), None, user_id)
        .await?)
}

#[derive(Deserialize)]
struct PathQuery {
    #[serde(default)]
    path: String,
}

async fn list_files(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
    Query(query): Query<PathQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let _ = load_job_for_view(&state, &actor, id).await?;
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
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let _ = load_job_for_view(&state, &actor, id).await?;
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
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
    Query(query): Query<PathQuery>,
) -> Result<Json<workspace::FileContentResponse>, ApiError> {
    let _ = load_job_for_view(&state, &actor, id).await?;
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
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
    Json(req): Json<WriteFileRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let _ = load_job_for_write(&state, &actor, id).await?;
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
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
) -> Result<Json<workspace::GitStatusResponse>, ApiError> {
    let _ = load_job_for_view(&state, &actor, id).await?;
    let target = state.manager.resolve_job_workspace_target(id).await?;
    Ok(Json(workspace::git_status(workspace_exec(&target, &state)).await?))
}

#[derive(Deserialize)]
struct OptionalPathQuery {
    path: Option<String>,
}

async fn git_diff(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
    Query(query): Query<OptionalPathQuery>,
) -> Result<Json<workspace::GitDiffResponse>, ApiError> {
    let _ = load_job_for_view(&state, &actor, id).await?;
    let target = state.manager.resolve_job_workspace_target(id).await?;
    Ok(Json(
        workspace::git_diff(workspace_exec(&target, &state), query.path.as_deref()).await?,
    ))
}

async fn git_commit(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(id): Path<Uuid>,
    Json(req): Json<GitCommitRequest>,
) -> Result<Json<workspace::GitActionResponse>, ApiError> {
    let _ = load_job_for_write(&state, &actor, id).await?;
    let author = actor_git_author(&actor);
    let target = state.manager.resolve_job_workspace_target(id).await?;
    let res = workspace::git_commit(workspace_exec(&target, &state), &req, Some(&author)).await?;
    state
        .manager
        .emit_notice(
            id,
            NoticeLevel::Info,
            format!(
                "Git commit by {}: {}",
                actor.display_name,
                req.message.trim()
            ),
        )
        .await;
    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "git.committed",
        Some("job"),
        Some(&id.to_string()),
        format!("Git commit: {}", req.message.trim()),
        serde_json::json!({ "author": author.name, "email": author.email }),
        ip,
    )
    .await;
    Ok(Json(res))
}

async fn git_push(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(id): Path<Uuid>,
) -> Result<Json<workspace::GitActionResponse>, ApiError> {
    let _ = load_job_for_write(&state, &actor, id).await?;
    let target = state.manager.resolve_job_workspace_target(id).await?;
    let auth = resolve_target_git_auth(&state, &target, actor.user_id).await?;
    let res = workspace::git_push(workspace_exec(&target, &state), auth.as_ref()).await?;
    state
        .manager
        .emit_notice(
            id,
            NoticeLevel::Info,
            format!(
                "Git push by {} succeeded: {}",
                actor.display_name, res.output
            ),
        )
        .await;
    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "git.pushed",
        Some("job"),
        Some(&id.to_string()),
        format!("Git push succeeded: {}", res.output),
        serde_json::json!({}),
        ip,
    )
    .await;
    Ok(Json(res))
}

async fn git_forge_info(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
) -> Result<Json<ForgeRemoteInfo>, ApiError> {
    let job = load_job_for_view(&state, &actor, id).await?;
    let target = state.manager.resolve_job_workspace_target(id).await?;
    let exec = workspace_exec(&target, &state);
    if !exec.is_git_repository().await? {
        return Ok(Json(ForgeRemoteInfo {
            is_git_repo: false,
            remote_url: None,
            forge_kind: None,
            host: None,
            api_origin: None,
            owner: None,
            repo: None,
            head_branch: None,
            default_base: None,
            has_api_token: false,
            gh_fallback_available: forge::gh_cli_available(),
        }));
    }

    let remote_url = exec.remote_origin_url().await;
    let parsed = remote_url
        .as_deref()
        .and_then(|u| forge::parse_git_remote(u, None));
    let head_branch = exec.current_branch_name().await?;
    let default_base = exec
        .default_base_branch()
        .await
        .or_else(|| job.base_branch.clone());

    let has_api_token = match parsed.as_ref() {
        Some(r) => state
            .settings
            .resolve_git_token_for_host(&r.host, actor.user_id)
            .await
            .ok()
            .flatten()
            .is_some(),
        None => false,
    };

    Ok(Json(ForgeRemoteInfo {
        is_git_repo: true,
        remote_url,
        forge_kind: parsed.as_ref().map(|r| r.kind),
        host: parsed.as_ref().map(|r| r.host.clone()),
        api_origin: parsed.as_ref().map(|r| r.api_origin.clone()),
        owner: parsed.as_ref().map(|r| r.owner.clone()),
        repo: parsed.as_ref().map(|r| r.repo.clone()),
        head_branch,
        default_base,
        has_api_token,
        gh_fallback_available: forge::gh_cli_available(),
    }))
}

async fn git_create_pr(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(id): Path<Uuid>,
    Json(req): Json<GitCreatePrRequest>,
) -> Result<Json<workspace::GitCreatePrResponse>, ApiError> {
    let job = load_job_for_write(&state, &actor, id).await?;
    let target = state.manager.resolve_job_workspace_target(id).await?;
    let exec = workspace_exec(&target, &state);
    let title = req.title.trim();
    if title.is_empty() {
        return Err(BurlError::InvalidRequest("PR title cannot be empty".to_string()).into());
    }

    let remote_url = exec.remote_origin_url().await;
    let parsed_remote = remote_url
        .as_deref()
        .and_then(|u| forge::parse_git_remote(u, req.forge_kind));

    let res = if let Some(remote) = parsed_remote {
        if let Some((token, _)) = state
            .settings
            .resolve_git_token_for_host(&remote.host, actor.user_id)
            .await?
        {
            let head = exec
                .current_branch_name()
                .await?
                .filter(|b| !b.is_empty() && b != "HEAD")
                .ok_or_else(|| {
                    BurlError::InvalidState(
                        "cannot create PR from detached HEAD; switch to a branch and push first"
                            .to_string(),
                    )
                })?;
            let base = req
                .base
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .or(exec.default_base_branch().await)
                .or(job.base_branch.clone())
                .unwrap_or_else(|| "main".to_string());
            if head == base {
                return Err(BurlError::InvalidRequest(format!(
                    "head branch '{head}' is the same as base branch '{base}'; push a feature branch first"
                ))
                .into());
            }
            forge::create_pull_request(
                state.forge.http(),
                &remote,
                &token,
                &head,
                &base,
                title,
                req.body.trim(),
                req.draft,
            )
            .await?
        } else if remote.kind == forge::ForgeKind::GitHub {
            workspace::git_create_pr(exec, &req).await?
        } else {
            return Err(BurlError::InvalidRequest(format!(
                "No HTTPS Personal Access Token configured for '{}' ({}). Add an HTTPS Token credential for '{}' in Settings → Git Credentials to create {} PRs directly.",
                remote.host,
                remote.kind.display_name(),
                remote.host,
                remote.kind.display_name()
            ))
            .into());
        }
    } else {
        workspace::git_create_pr(exec, &req).await?
    };

    state
        .manager
        .emit_notice(
            id,
            NoticeLevel::Info,
            match &res.url {
                Some(url) => format!("Pull request created by {}: {url}", actor.display_name),
                None => format!(
                    "Pull request created by {}: {}",
                    actor.display_name,
                    title
                ),
            },
        )
        .await;
    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "git.pr_created",
        Some("job"),
        Some(&id.to_string()),
        format!("Created pull request: {title}"),
        serde_json::json!({ "url": res.url, "provider": res.provider }),
        ip,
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
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
    Query(query): Query<SearchQuery>,
) -> Result<Json<workspace::WorkspaceSearchResponse>, ApiError> {
    let _ = load_job_for_view(&state, &actor, id).await?;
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
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
    Json(req): Json<MkdirRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let _ = load_job_for_write(&state, &actor, id).await?;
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
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
    Json(req): Json<RenamePathRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let _ = load_job_for_write(&state, &actor, id).await?;
    match state.manager.resolve_job_workspace_target(id).await? {
        WorkspaceTarget::Local(ws) => workspace::rename_path(&ws, &req)?,
        WorkspaceTarget::RemoteExec(job_id) => {
            workspace::rename_path_remote(state.manager.runner().as_ref(), job_id, &req).await?
        }
    }
    Ok(Json(
        serde_json::json!({ "ok": true, "from": req.from, "to": req.to }),
    ))
}

async fn delete_workspace_file(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
    Query(query): Query<PathQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let _ = load_job_for_write(&state, &actor, id).await?;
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
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
    Json(req): Json<GitPathRequest>,
) -> Result<Json<workspace::GitActionResponse>, ApiError> {
    let _ = load_job_for_write(&state, &actor, id).await?;
    let target = state.manager.resolve_job_workspace_target(id).await?;
    Ok(Json(workspace::git_stage(workspace_exec(&target, &state), &req).await?))
}

async fn git_unstage(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
    Json(req): Json<GitPathRequest>,
) -> Result<Json<workspace::GitActionResponse>, ApiError> {
    let _ = load_job_for_write(&state, &actor, id).await?;
    let target = state.manager.resolve_job_workspace_target(id).await?;
    Ok(Json(workspace::git_unstage(workspace_exec(&target, &state), &req).await?))
}

async fn git_discard(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
    Json(req): Json<GitDiscardRequest>,
) -> Result<Json<workspace::GitActionResponse>, ApiError> {
    let _ = load_job_for_write(&state, &actor, id).await?;
    let target = state.manager.resolve_job_workspace_target(id).await?;
    Ok(Json(workspace::git_discard(workspace_exec(&target, &state), &req).await?))
}

async fn git_branches(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
) -> Result<Json<workspace::GitBranchesResponse>, ApiError> {
    let _ = load_job_for_view(&state, &actor, id).await?;
    let target = state.manager.resolve_job_workspace_target(id).await?;
    Ok(Json(workspace::git_branches(workspace_exec(&target, &state)).await?))
}

async fn git_checkout(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
    Json(req): Json<GitCheckoutRequest>,
) -> Result<Json<workspace::GitActionResponse>, ApiError> {
    let _ = load_job_for_write(&state, &actor, id).await?;
    let target = state.manager.resolve_job_workspace_target(id).await?;
    let res = workspace::git_checkout(workspace_exec(&target, &state), &req).await?;
    state
        .manager
        .emit_notice(
            id,
            NoticeLevel::Info,
            format!("Git checkout: {}", res.output),
        )
        .await;
    Ok(Json(res))
}

async fn git_fetch(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
) -> Result<Json<workspace::GitActionResponse>, ApiError> {
    let _ = load_job_for_write(&state, &actor, id).await?;
    let target = state.manager.resolve_job_workspace_target(id).await?;
    let auth = resolve_target_git_auth(&state, &target, actor.user_id).await?;
    Ok(Json(
        workspace::git_fetch(workspace_exec(&target, &state), auth.as_ref()).await?,
    ))
}

async fn git_pull(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
) -> Result<Json<workspace::GitActionResponse>, ApiError> {
    let _ = load_job_for_write(&state, &actor, id).await?;
    let target = state.manager.resolve_job_workspace_target(id).await?;
    let auth = resolve_target_git_auth(&state, &target, actor.user_id).await?;
    let res = workspace::git_pull(workspace_exec(&target, &state), auth.as_ref()).await?;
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
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
    Query(query): Query<GitLogQuery>,
) -> Result<Json<workspace::GitLogResponse>, ApiError> {
    let _ = load_job_for_view(&state, &actor, id).await?;
    let target = state.manager.resolve_job_workspace_target(id).await?;
    Ok(Json(
        workspace::git_log(workspace_exec(&target, &state), query.limit).await?,
    ))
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
    Extension(actor): Extension<ActorContext>,
    Json(req): Json<CloneRepoRequest>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    require_create_jobs(&actor)?;
    let auth = state
        .settings
        .resolve_git_auth_for_user(Some(&req.url), req.credential_id.as_deref(), actor.user_id)
        .await?;
    let repo = repos::clone_or_fetch_repo(
        state.manager.repos_dir(),
        &req.url,
        req.name.as_deref(),
        auth.as_ref(),
    )
    .await?;
    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({ "repo": repo })),
    ))
}

// --- Phase 7B & 9A: Settings (Scoped Git Credentials, Model Providers, CLI Runtimes & Policies) ---

async fn list_git_credentials(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let credentials = state
        .settings
        .list_git_credentials_for_actor(&actor)
        .await?;
    Ok(Json(serde_json::json!({ "credentials": credentials })))
}

async fn upsert_git_credential(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(req): Json<UpsertGitCredentialRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_create_jobs(&actor)?;
    let owner = actor.user_id.map(|uid| (uid, actor.display_name.clone()));
    let credential = state
        .settings
        .upsert_git_credential_for_actor(req, owner, actor.role.can_manage_system())
        .await?;
    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "settings.git_credential_saved",
        Some("git_credential"),
        Some(&credential.id),
        format!(
            "Saved {} Git credential '{}' ({})",
            credential.scope, credential.name, credential.host
        ),
        serde_json::json!({ "scope": credential.scope, "host": credential.host }),
        ip,
    )
    .await;
    Ok(Json(serde_json::json!({ "credential": credential })))
}

async fn delete_git_credential(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    state
        .settings
        .delete_git_credential_for_actor(&id, &actor)
        .await?;
    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "settings.git_credential_deleted",
        Some("git_credential"),
        Some(&id),
        format!("Deleted Git credential {id}"),
        serde_json::json!({}),
        ip,
    )
    .await;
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
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(req): Json<UpsertModelProviderRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_system_admin(&actor)?;
    let provider = state.settings.upsert_provider(req).await?;
    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "settings.provider_saved",
        Some("model_provider"),
        Some(&provider.id),
        format!("Saved model provider '{}'", provider.name),
        serde_json::json!({ "kind": provider.kind }),
        ip,
    )
    .await;
    Ok(Json(serde_json::json!({ "provider": provider })))
}

async fn delete_provider(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    require_system_admin(&actor)?;
    state.settings.delete_provider(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn test_provider(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_system_admin(&actor)?;
    let result = state.settings.test_provider(&id).await?;
    Ok(Json(serde_json::json!({ "result": result })))
}

async fn discover_models(
    State(state): State<AppState>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let models = state.settings.discover_models().await?;
    Ok(Json(serde_json::json!({ "models": models })))
}

async fn list_runtimes(State(state): State<AppState>) -> Result<Json<serde_json::Value>, ApiError> {
    let runtimes = state.settings.list_runtime_configs().await?;
    Ok(Json(serde_json::json!({ "runtimes": runtimes })))
}

async fn upsert_runtime(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(kind_str): Path<String>,
    Json(req): Json<UpsertRuntimeConfigRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_system_admin(&actor)?;
    let kind: AgentKind = kind_str
        .trim()
        .to_ascii_lowercase()
        .parse()
        .map_err(|e: String| ApiError(BurlError::InvalidRequest(e)))?;
    let runtime = state.settings.upsert_runtime_config(kind, req).await?;
    Ok(Json(serde_json::json!({ "runtime": runtime })))
}

async fn test_runtime(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(kind_str): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_system_admin(&actor)?;
    let kind: AgentKind = kind_str
        .trim()
        .to_ascii_lowercase()
        .parse()
        .map_err(|e: String| ApiError(BurlError::InvalidRequest(e)))?;
    let result = state.settings.test_runtime(kind).await?;
    Ok(Json(serde_json::json!({ "result": result })))
}

async fn list_runtime_plugins(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_system_admin(&actor)?;
    let plugins = state.settings.list_runtime_plugins().await?;
    let starters = starter_runtime_plugins();
    Ok(Json(serde_json::json!({
        "plugins": plugins,
        "starters": starters,
    })))
}

async fn upsert_runtime_plugin(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Json(req): Json<UpsertRuntimePluginRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_system_admin(&actor)?;
    let plugin = state.settings.upsert_runtime_plugin(req).await?;
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "runtime_plugin.upsert",
        Some("runtime_plugin"),
        Some(&plugin.id),
        format!("Saved runtime plugin '{}' ({})", plugin.display_name, plugin.id),
        serde_json::json!({
            "display_name": plugin.display_name,
            "protocol": plugin.protocol,
            "binary": plugin.binary,
        }),
        None,
    )
    .await;
    Ok(Json(serde_json::json!({ "plugin": plugin })))
}

async fn delete_runtime_plugin(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_system_admin(&actor)?;
    let deleted = state.settings.delete_runtime_plugin(&id).await?;
    if deleted {
        record_control_audit(
            state.manager.store(),
            Some(&actor),
            "runtime_plugin.delete",
            Some("runtime_plugin"),
            Some(&id),
            format!("Deleted runtime plugin '{id}'"),
            serde_json::json!({}),
            None,
        )
        .await;
    }
    Ok(Json(serde_json::json!({ "deleted": deleted })))
}

async fn test_runtime_plugin(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_system_admin(&actor)?;
    let result = state.settings.test_runtime_plugin(&id).await?;
    Ok(Json(serde_json::json!({ "result": result })))
}

async fn read_cli_config(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(tool): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_system_admin(&actor)?;
    let config = state.settings.read_cli_config(&tool)?;
    Ok(Json(serde_json::json!({ "config": config })))
}

async fn write_cli_config(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(tool): Path<String>,
    Json(req): Json<WriteCliConfigRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_system_admin(&actor)?;
    let config = state.settings.write_cli_config(&tool, &req.content)?;
    Ok(Json(serde_json::json!({ "config": config })))
}

async fn sync_cli_config(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(tool): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_system_admin(&actor)?;
    let config = state.settings.sync_cli_config_from_providers(&tool).await?;
    Ok(Json(serde_json::json!({ "config": config })))
}

// --- Phase 8C: Command & Path Policy Guardrails ---

async fn list_policies(State(state): State<AppState>) -> Result<Json<serde_json::Value>, ApiError> {
    let rules = state.settings.list_policy_rules().await?;
    Ok(Json(serde_json::json!({ "rules": rules })))
}

async fn upsert_policy(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(req): Json<UpsertPolicyRuleRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_system_admin(&actor)?;
    let rule = state.settings.upsert_policy_rule(req).await?;
    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "settings.policy_saved",
        Some("policy_rule"),
        Some(&rule.id),
        format!("Saved policy rule '{}'", rule.name),
        serde_json::json!({ "action": rule.action, "target": rule.target }),
        ip,
    )
    .await;
    Ok(Json(serde_json::json!({ "rule": rule })))
}

async fn delete_policy(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    require_system_admin(&actor)?;
    state.settings.delete_policy_rule(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn reset_policies(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_system_admin(&actor)?;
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
        Some(a) => Some(
            a.to_ascii_lowercase()
                .parse::<AgentKind>()
                .map_err(|e| ApiError(BurlError::InvalidRequest(e)))?,
        ),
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

async fn visible_job_ids_for_non_admin(
    state: &AppState,
    actor: &ActorContext,
) -> Result<Option<HashSet<Uuid>>, ApiError> {
    if actor.role.can_manage_system() {
        return Ok(None);
    }
    let jobs = state.manager.store().list_jobs().await?;
    let set = jobs
        .into_iter()
        .filter(|j| actor_can_view_job(actor, j))
        .map(|j| j.id)
        .collect();
    Ok(Some(set))
}

async fn verify_job_audit_access(
    state: &AppState,
    actor: &ActorContext,
    id: Uuid,
) -> Result<burl_core::JobAuditSummary, ApiError> {
    if let Some(job) = state.manager.store().get_job(id).await? {
        if !actor_can_view_job(actor, &job) {
            return Err(ApiError(BurlError::Forbidden(
                "you do not have permission to view this private job's audit trail".to_string(),
            )));
        }
        return Ok(state.manager.store().get_job_audit(id).await?);
    }
    // Job itself was deleted/pruned; retained audit rows are restricted to Admin/Operator.
    let summary = state.manager.store().get_job_audit(id).await?;
    if summary.commands.is_empty() && summary.file_changes.is_empty() {
        return Err(ApiError(BurlError::JobNotFound(id)));
    }
    require_system_admin(actor)?;
    Ok(summary)
}

async fn get_job_audit(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
) -> Result<Json<burl_core::JobAuditSummary>, ApiError> {
    let summary = verify_job_audit_access(&state, &actor, id).await?;
    Ok(Json(summary))
}

async fn export_job_audit(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
    Query(query): Query<AuditExportFormatQuery>,
) -> Result<Response, ApiError> {
    let summary = verify_job_audit_access(&state, &actor, id).await?;
    let fmt = query.format.as_deref().unwrap_or("json");
    let (content_type, ext, body) = audit::export_job_summary(&summary, fmt);
    let filename = format!("burl-audit-job-{}.{ext}", &id.to_string()[..8]);
    Ok(attachment_response(content_type, &filename, body))
}

async fn list_audit_commands(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Query(query): Query<GlobalAuditQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let filter = build_audit_filter(&query)?;
    let visible = visible_job_ids_for_non_admin(&state, &actor).await?;
    let mut commands = state.manager.store().list_command_runs(&filter).await?;
    if let Some(allowed) = visible {
        commands.retain(|c| allowed.contains(&c.job_id));
    }
    Ok(Json(serde_json::json!({ "commands": commands })))
}

async fn list_audit_changes(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Query(query): Query<GlobalAuditQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let filter = build_audit_filter(&query)?;
    let visible = visible_job_ids_for_non_admin(&state, &actor).await?;
    let mut file_changes = state.manager.store().list_file_changes(&filter).await?;
    if let Some(allowed) = visible {
        file_changes.retain(|c| allowed.contains(&c.job_id));
    }
    Ok(Json(serde_json::json!({ "file_changes": file_changes })))
}

async fn export_global_audit(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Query(query): Query<GlobalAuditQuery>,
) -> Result<Response, ApiError> {
    let filter = build_audit_filter(&query)?;
    let visible = visible_job_ids_for_non_admin(&state, &actor).await?;
    let mut commands = state.manager.store().list_command_runs(&filter).await?;
    let mut file_changes = state.manager.store().list_file_changes(&filter).await?;
    if let Some(allowed) = visible {
        commands.retain(|c| allowed.contains(&c.job_id));
        file_changes.retain(|c| allowed.contains(&c.job_id));
    }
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
    Ok(attachment_response(content_type, &filename, body))
}

fn attachment_response(
    content_type: &str,
    filename: &str,
    body: impl IntoResponse,
) -> Response {
    let mut resp = (StatusCode::OK, body).into_response();
    let ct = HeaderValue::from_str(content_type)
        .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream"));
    let disp = HeaderValue::from_str(&format!("attachment; filename=\"{filename}\""))
        .unwrap_or_else(|_| HeaderValue::from_static("attachment"));
    resp.headers_mut().insert(header::CONTENT_TYPE, ct);
    resp.headers_mut().insert(header::CONTENT_DISPOSITION, disp);
    resp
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

// ---------------------------------------------------------------------------
// Phase 15: Live App Preview Proxy & Listening Port Detection
// ---------------------------------------------------------------------------

async fn get_job_lsp_status(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let _ = load_job_for_view(&state, &actor, id).await?;
    match state.manager.resolve_job_workspace_target(id).await? {
        WorkspaceTarget::Local(path) => {
            let servers = lsp::list_available_servers(&path);
            Ok(Json(serde_json::json!({
                "supported": true,
                "servers": servers,
            })))
        }
        WorkspaceTarget::RemoteExec(_) => Ok(Json(serde_json::json!({
            "supported": false,
            "servers": [],
        }))),
    }
}

async fn job_lsp_ws(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path((id, language)): Path<(Uuid, String)>,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let _ = load_job_for_view(&state, &actor, id).await?;
    let ws_path = match state.manager.resolve_job_workspace_target(id).await? {
        WorkspaceTarget::Local(path) => path,
        WorkspaceTarget::RemoteExec(_) => {
            return Err(ApiError::from(BurlError::InvalidRequest(
                "LSP proxy requires a local worktree or mounted shared workspace PVC".to_string(),
            )));
        }
    };
    let (lang, cmd_spec) = lsp::prepare_lsp_session(&language, &ws_path)?;
    let shutdown = state.shutdown_token.clone();
    Ok(ws.on_upgrade(move |socket| {
        lsp::handle_lsp_websocket(socket, lang, cmd_spec, ws_path, shutdown)
    }))
}

async fn list_job_ports(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let _ = load_job_for_view(&state, &actor, id).await?;
    let pty_pid = state.pty.session_pid(id).await;
    let ports = preview::detect_listening_ports(
        state.manager.runner().as_ref(),
        id,
        pty_pid,
        &state.preview_policy,
    )
    .await?;
    Ok(Json(serde_json::json!({
        "ports": ports,
        "preview_enabled": state.preview_policy.enabled,
        "runner": state.manager.runner_name(),
    })))
}

async fn preview_proxy_root(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path((id, port)): Path<(Uuid, u16)>,
    req: Request,
) -> Result<Response, ApiError> {
    let _ = load_job_for_view(&state, &actor, id).await?;
    state.preview_policy.is_port_allowed(port)?;

    // Redirect bare GET/HEAD `/preview/{port}` -> `/preview/{port}/` so relative assets resolve.
    if !is_websocket_upgrade(&req) && matches!(*req.method(), Method::GET | Method::HEAD) {
        let mut target = format!("/api/v1/jobs/{id}/preview/{port}/");
        if let Some(q) = req.uri().query() {
            target.push('?');
            target.push_str(q);
        }
        return Ok(Redirect::temporary(&target).into_response());
    }

    dispatch_preview_proxy(state, id, port, String::new(), req).await
}

async fn preview_proxy_path(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path((id, port, path)): Path<(Uuid, u16, String)>,
    req: Request,
) -> Result<Response, ApiError> {
    let _ = load_job_for_view(&state, &actor, id).await?;
    dispatch_preview_proxy(state, id, port, path, req).await
}

async fn dispatch_preview_proxy(
    state: AppState,
    job_id: Uuid,
    port: u16,
    subpath: String,
    req: Request,
) -> Result<Response, ApiError> {
    let query = req.uri().query().map(ToString::to_string);
    if is_websocket_upgrade(&req) {
        let (mut parts, _body) = req.into_parts();
        let headers_clone = parts.headers.clone();
        let ws = WebSocketUpgrade::from_request_parts(&mut parts, &state)
            .await
            .map_err(|e| BurlError::InvalidRequest(format!("invalid websocket upgrade: {e}")))?;
        let resp = preview::proxy_websocket_upgrade(
            ws,
            &headers_clone,
            preview::WsProxyParams {
                runner: Arc::clone(state.manager.runner()),
                policy: state.preview_policy.clone(),
                job_id,
                port,
                subpath,
                query,
            },
        )
        .await?;
        return Ok(resp);
    }

    let (parts, body) = req.into_parts();
    let resp = preview::proxy_http_request(
        ProxyContext {
            client: &state.preview_client,
            runner: state.manager.runner().as_ref(),
            policy: &state.preview_policy,
            trusted_auth_header: state.trusted_auth_header.as_deref(),
            job_id,
            port,
            subpath,
            query,
        },
        parts.method,
        parts.headers,
        body,
    )
    .await?;
    Ok(resp)
}

async fn terminal_ws(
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
        let session = state
            .pty
            .get_or_spawn(id, cwd, query.cols, query.rows)
            .await?;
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
            (scrollback, TerminalOutputRx::Local(live_rx), TerminalSink::Local(session))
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
        let frame = serde_json::json!({ "type": "output", "data": String::from_utf8_lossy(&scrollback) });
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
struct StreamQuery {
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

async fn job_stream_ws(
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

async fn dashboard_stream_ws(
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

    if let Ok(all_jobs) = manager.store().list_jobs().await {
        let jobs: Vec<Job> = all_jobs
            .into_iter()
            .filter(|j| actor_can_view_job(&actor, j))
            .collect();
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
                            | DashboardEvent::JobUpdated { job } => actor_can_view_job(&actor, job),
                            DashboardEvent::JobDeleted { .. } => true,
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
            BurlError::Unauthorized(_) => StatusCode::UNAUTHORIZED,
            BurlError::Forbidden(_) => StatusCode::FORBIDDEN,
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


// ---------------------------------------------------------------------------
// Phase 10: Pipelines (DAGs), Artifacts, Triggers & MCP / Knowledge Sources
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct ImportPipelinesRequest {
    #[serde(default)]
    repo_path: String,
}

#[derive(Debug, Deserialize)]
struct ListPipelineRunsQuery {
    #[serde(default)]
    pipeline_id: Option<Uuid>,
    #[serde(default)]
    limit: Option<usize>,
}

async fn load_pipeline_for_view(
    state: &AppState,
    actor: &ActorContext,
    id: Uuid,
) -> Result<burl_core::Pipeline, ApiError> {
    let pipeline = state
        .pipelines
        .get_pipeline(id)
        .await?
        .ok_or_else(|| BurlError::InvalidRequest(format!("pipeline '{id}' not found")))?;
    if !actor
        .role
        .can_view_job(pipeline.visibility, actor.owns_job(pipeline.created_by))
    {
        return Err(ApiError(BurlError::Forbidden(
            "you do not have permission to access this private pipeline".to_string(),
        )));
    }
    Ok(pipeline)
}

async fn load_pipeline_for_write(
    state: &AppState,
    actor: &ActorContext,
    id: Uuid,
) -> Result<burl_core::Pipeline, ApiError> {
    let pipeline = state
        .pipelines
        .get_pipeline(id)
        .await?
        .ok_or_else(|| BurlError::InvalidRequest(format!("pipeline '{id}' not found")))?;
    if !actor
        .role
        .can_write_job(actor.owns_job(pipeline.created_by))
    {
        return Err(ApiError(BurlError::Forbidden(
            "you do not have permission to modify this pipeline".to_string(),
        )));
    }
    Ok(pipeline)
}

async fn load_pipeline_run_for_view(
    state: &AppState,
    actor: &ActorContext,
    run_id: Uuid,
) -> Result<burl_core::PipelineRun, ApiError> {
    let run = state
        .manager
        .store()
        .get_pipeline_run(run_id)
        .await?
        .ok_or_else(|| BurlError::InvalidRequest(format!("pipeline run '{run_id}' not found")))?;
    if !actor
        .role
        .can_view_job(run.visibility, actor.owns_job(run.created_by))
    {
        return Err(ApiError(BurlError::Forbidden(
            "you do not have permission to view this private pipeline run".to_string(),
        )));
    }
    Ok(run)
}

async fn load_pipeline_run_for_approve_or_halt(
    state: &AppState,
    actor: &ActorContext,
    run_id: Uuid,
) -> Result<burl_core::PipelineRun, ApiError> {
    let run = load_pipeline_run_for_view(state, actor, run_id).await?;
    if !actor
        .role
        .can_approve_or_halt_job(run.visibility, actor.owns_job(run.created_by))
    {
        return Err(ApiError(BurlError::Forbidden(
            "you do not have permission to approve or halt this pipeline run".to_string(),
        )));
    }
    Ok(run)
}

async fn list_pipeline_templates() -> impl IntoResponse {
    Json(serde_json::json!({
        "templates": starter_pipeline_templates(),
    }))
}

async fn list_pipelines(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
) -> Result<impl IntoResponse, ApiError> {
    let all = state.pipelines.list_pipelines().await?;
    let visible: Vec<_> = all
        .into_iter()
        .filter(|p| actor.role.can_view_job(p.visibility, actor.owns_job(p.created_by)))
        .collect();
    Ok(Json(serde_json::json!({ "pipelines": visible })))
}

async fn get_pipeline(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
) -> Result<impl IntoResponse, ApiError> {
    let pipeline = load_pipeline_for_view(&state, &actor, id).await?;
    let layers = burl_core::topological_layers(&pipeline.definition).unwrap_or_default();
    Ok(Json(serde_json::json!({
        "pipeline": pipeline,
        "layers": layers,
    })))
}

async fn create_pipeline(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Json(req): Json<UpsertPipelineRequest>,
) -> Result<impl IntoResponse, ApiError> {
    require_create_jobs(&actor)?;
    let res = state.pipelines.create_pipeline(req, &actor).await?;
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "pipeline.created",
        Some("pipeline"),
        Some(&res.pipeline.id.to_string()),
        format!("Created pipeline '{}'", res.pipeline.name),
        serde_json::json!({
            "steps": res.pipeline.definition.steps.len(),
            "schedule_cron": res.pipeline.schedule_cron,
            "webhook_enabled": res.pipeline.webhook_enabled,
        }),
        None,
    )
    .await;
    Ok((StatusCode::CREATED, Json(res)))
}

async fn update_pipeline(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
    Json(req): Json<UpsertPipelineRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let _existing = load_pipeline_for_write(&state, &actor, id).await?;
    let res = state.pipelines.update_pipeline(id, req).await?;
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "pipeline.updated",
        Some("pipeline"),
        Some(&id.to_string()),
        format!("Updated pipeline '{}'", res.pipeline.name),
        serde_json::json!({ "steps": res.pipeline.definition.steps.len() }),
        None,
    )
    .await;
    Ok(Json(res))
}

async fn delete_pipeline(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
) -> Result<impl IntoResponse, ApiError> {
    let existing = load_pipeline_for_write(&state, &actor, id).await?;
    let deleted = state.pipelines.delete_pipeline(id).await?;
    if deleted {
        record_control_audit(
            state.manager.store(),
            Some(&actor),
            "pipeline.deleted",
            Some("pipeline"),
            Some(&id.to_string()),
            format!("Deleted pipeline '{}'", existing.name),
            serde_json::json!({}),
            None,
        )
        .await;
    }
    Ok(Json(serde_json::json!({ "deleted": deleted })))
}

async fn import_repo_pipelines(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Json(req): Json<ImportPipelinesRequest>,
) -> Result<impl IntoResponse, ApiError> {
    require_create_jobs(&actor)?;
    let imported = state
        .pipelines
        .import_repo_pipelines(&req.repo_path, &actor)
        .await?;
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "pipeline.imported",
        Some("repo"),
        Some(&req.repo_path),
        format!("Imported {} pipeline(s) from .burl/pipelines", imported.len()),
        serde_json::json!({ "count": imported.len() }),
        None,
    )
    .await;
    Ok(Json(serde_json::json!({ "pipelines": imported })))
}

async fn rotate_pipeline_webhook(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
) -> Result<impl IntoResponse, ApiError> {
    let _existing = load_pipeline_for_write(&state, &actor, id).await?;
    let (pipeline, webhook_secret) = state.pipelines.rotate_webhook_secret(id).await?;
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "pipeline.webhook_rotated",
        Some("pipeline"),
        Some(&id.to_string()),
        format!("Rotated inbound webhook secret for '{}'", pipeline.name),
        serde_json::json!({}),
        None,
    )
    .await;
    Ok(Json(serde_json::json!({
        "pipeline": pipeline,
        "webhook_secret": webhook_secret,
    })))
}


// --- Milestone 1: Native Forgejo / Gitea / GitHub / GitLab Integrations ---

async fn list_forge_integrations(
    State(state): State<AppState>,
    Extension(_actor): Extension<ActorContext>,
) -> Result<impl IntoResponse, ApiError> {
    let integrations = state.forge.list_integrations().await?;
    Ok(Json(serde_json::json!({ "integrations": integrations })))
}

async fn upsert_forge_integration(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(req): Json<UpsertForgeIntegrationRequest>,
) -> Result<impl IntoResponse, ApiError> {
    require_system_admin(&actor)?;
    let res = state.forge.upsert_integration(req).await?;
    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "forge.integration_upserted",
        Some("forge_integration"),
        Some(&res.integration.id),
        format!(
            "Saved {} webhook integration '{}'",
            res.integration.forge_kind.display_name(),
            res.integration.name
        ),
        serde_json::json!({
            "forge_kind": res.integration.forge_kind,
            "repo_path": res.integration.repo_path,
        }),
        ip,
    )
    .await;
    Ok((StatusCode::OK, Json(res)))
}

async fn rotate_forge_integration_secret(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    require_system_admin(&actor)?;
    let (integration, webhook_secret) = state.forge.rotate_secret(&id).await?;
    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "forge.integration_secret_rotated",
        Some("forge_integration"),
        Some(&integration.id),
        format!("Rotated webhook secret for '{}'", integration.name),
        serde_json::json!({}),
        ip,
    )
    .await;
    Ok(Json(serde_json::json!({
        "integration": integration,
        "webhook_secret": webhook_secret,
    })))
}

async fn delete_forge_integration(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    require_system_admin(&actor)?;
    let deleted = state.forge.delete_integration(&id).await?;
    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "forge.integration_deleted",
        Some("forge_integration"),
        Some(&id),
        format!("Deleted forge webhook integration '{id}'"),
        serde_json::json!({ "deleted": deleted }),
        ip,
    )
    .await;
    Ok(Json(serde_json::json!({ "deleted": deleted })))
}

async fn trigger_forge_webhook(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<impl IntoResponse, ApiError> {
    let outcome = state.forge.handle_webhook(&id, &headers, &body).await?;
    if outcome.accepted {
        record_control_audit(
            state.manager.store(),
            None,
            "forge.webhook_triggered",
            Some("job"),
            outcome.job_id.map(|j| j.to_string()).as_deref(),
            format!("Forge webhook '{id}' triggered job ({})", outcome.action),
            serde_json::json!({ "integration_id": id, "action": outcome.action }),
            None,
        )
        .await;
        Ok((StatusCode::ACCEPTED, Json(outcome)))
    } else {
        Ok((StatusCode::OK, Json(outcome)))
    }
}

async fn trigger_pipeline_webhook(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<impl IntoResponse, ApiError> {
    let sig = headers
        .get("x-hub-signature-256")
        .or_else(|| headers.get("x-burl-signature-256"))
        .and_then(|v| v.to_str().ok());
    let secret = headers
        .get("x-burl-webhook-secret")
        .and_then(|v| v.to_str().ok());
    let event = headers
        .get("x-github-event")
        .or_else(|| headers.get("x-burl-event"))
        .and_then(|v| v.to_str().ok());

    let detail = state
        .pipelines
        .verify_and_trigger_webhook(id, &body, sig, secret, event)
        .await?;
    record_control_audit(
        state.manager.store(),
        None,
        "pipeline.webhook_triggered",
        Some("pipeline_run"),
        Some(&detail.run.id.to_string()),
        format!("Webhook triggered pipeline '{}'", detail.run.pipeline_name),
        serde_json::json!({ "pipeline_id": id, "event": event }),
        None,
    )
    .await;
    Ok((StatusCode::ACCEPTED, Json(detail)))
}

async fn list_runs_for_pipeline(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
) -> Result<impl IntoResponse, ApiError> {
    let _pipeline = load_pipeline_for_view(&state, &actor, id).await?;
    let runs = state.pipelines.list_runs(Some(id), 50).await?;
    Ok(Json(serde_json::json!({ "runs": runs })))
}

async fn trigger_pipeline_run(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
    body: Option<Json<TriggerPipelineRunRequest>>,
) -> Result<impl IntoResponse, ApiError> {
    require_create_jobs(&actor)?;
    let pipeline = load_pipeline_for_view(&state, &actor, id).await?;
    let req = body.map(|Json(v)| v).unwrap_or_default();
    let detail = state
        .pipelines
        .trigger_run(id, PipelineTriggerKind::Manual, &actor, req.inputs, None)
        .await?;
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "pipeline.run_triggered",
        Some("pipeline_run"),
        Some(&detail.run.id.to_string()),
        format!("Triggered pipeline '{}'", pipeline.name),
        serde_json::json!({ "pipeline_id": id }),
        None,
    )
    .await;
    Ok((StatusCode::CREATED, Json(detail)))
}

async fn list_all_pipeline_runs(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Query(q): Query<ListPipelineRunsQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let runs = state
        .pipelines
        .list_runs(q.pipeline_id, q.limit.unwrap_or(50))
        .await?;
    let visible: Vec<_> = runs
        .into_iter()
        .filter(|r| actor.role.can_view_job(r.visibility, actor.owns_job(r.created_by)))
        .collect();
    Ok(Json(serde_json::json!({ "runs": visible })))
}

async fn get_pipeline_run_detail(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(run_id): Path<Uuid>,
) -> Result<impl IntoResponse, ApiError> {
    let _run = load_pipeline_run_for_view(&state, &actor, run_id).await?;
    let detail = state
        .pipelines
        .get_run_detail(run_id)
        .await?
        .ok_or_else(|| BurlError::InvalidRequest(format!("pipeline run '{run_id}' not found")))?;
    Ok(Json(detail))
}

async fn cancel_pipeline_run(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(run_id): Path<Uuid>,
) -> Result<impl IntoResponse, ApiError> {
    let _run = load_pipeline_run_for_approve_or_halt(&state, &actor, run_id).await?;
    let run = state.pipelines.cancel_run(run_id).await?;
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "pipeline.run_cancelled",
        Some("pipeline_run"),
        Some(&run_id.to_string()),
        format!("Cancelled pipeline run for '{}'", run.pipeline_name),
        serde_json::json!({}),
        None,
    )
    .await;
    Ok(Json(serde_json::json!({ "run": run })))
}

async fn approve_pipeline_step(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path((run_id, step_key)): Path<(Uuid, String)>,
    Json(req): Json<ApprovePipelineStepRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let run = load_pipeline_run_for_approve_or_halt(&state, &actor, run_id).await?;
    let approved = req.approved;
    let step = state
        .pipelines
        .resolve_approval(run_id, &step_key, req, &actor)
        .await?;
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        if approved {
            "pipeline.step_approved"
        } else {
            "pipeline.step_denied"
        },
        Some("pipeline_step"),
        Some(&format!("{run_id}:{step_key}")),
        format!(
            "{} approval gate '{}' on pipeline '{}'",
            if approved { "Approved" } else { "Denied" },
            step_key,
            run.pipeline_name
        ),
        serde_json::json!({ "run_id": run_id, "step_key": step_key, "approved": approved }),
        None,
    )
    .await;
    Ok(Json(serde_json::json!({ "step": step })))
}

async fn list_pipeline_run_artifacts(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(run_id): Path<Uuid>,
) -> Result<impl IntoResponse, ApiError> {
    let _run = load_pipeline_run_for_view(&state, &actor, run_id).await?;
    let artifacts = state
        .manager
        .store()
        .list_pipeline_artifacts(run_id, None)
        .await?;
    Ok(Json(serde_json::json!({ "artifacts": artifacts })))
}

async fn download_pipeline_artifact(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(artifact_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    let art = state
        .manager
        .store()
        .get_pipeline_artifact(artifact_id)
        .await?
        .ok_or_else(|| BurlError::InvalidRequest(format!("artifact '{artifact_id}' not found")))?;
    let _run = load_pipeline_run_for_view(&state, &actor, art.run_id).await?;
    let bytes = state.pipelines.artifacts().read_artifact_bytes(&art).await?;
    let safe_filename: String = art
        .name
        .rsplit('/')
        .next()
        .unwrap_or("artifact.bin")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        .collect();
    let filename = if safe_filename.is_empty() {
        "artifact.bin".to_string()
    } else {
        safe_filename
    };
    Ok(attachment_response(&art.content_type, &filename, bytes))
}

// --- Phase 10C: MCP Servers & Knowledge Sources ---

async fn list_mcp_servers(State(state): State<AppState>) -> Result<impl IntoResponse, ApiError> {
    let servers = state.settings.list_mcp_servers().await?;
    Ok(Json(serde_json::json!({ "servers": servers })))
}

async fn upsert_mcp_server(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Json(req): Json<UpsertMcpServerRequest>,
) -> Result<impl IntoResponse, ApiError> {
    require_system_admin(&actor)?;
    let server = state.settings.upsert_mcp_server(req).await?;
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "settings.mcp_server_saved",
        Some("mcp_server"),
        Some(&server.id),
        format!("Saved MCP server '{}'", server.name),
        serde_json::json!({ "transport": server.transport }),
        None,
    )
    .await;
    Ok(Json(serde_json::json!({ "server": server })))
}

async fn delete_mcp_server(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    require_system_admin(&actor)?;
    let deleted = state.settings.delete_mcp_server(&id).await?;
    if deleted {
        record_control_audit(
            state.manager.store(),
            Some(&actor),
            "settings.mcp_server_deleted",
            Some("mcp_server"),
            Some(&id),
            format!("Deleted MCP server '{id}'"),
            serde_json::json!({}),
            None,
        )
        .await;
    }
    Ok(Json(serde_json::json!({ "deleted": deleted })))
}

async fn test_mcp_server(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    require_system_admin(&actor)?;
    let result = state.settings.test_mcp_server(&id).await?;
    Ok(Json(result))
}

async fn list_knowledge_sources(
    State(state): State<AppState>,
) -> Result<impl IntoResponse, ApiError> {
    let sources = state.settings.list_knowledge_sources().await?;
    Ok(Json(serde_json::json!({ "sources": sources })))
}

async fn upsert_knowledge_source(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Json(req): Json<UpsertKnowledgeSourceRequest>,
) -> Result<impl IntoResponse, ApiError> {
    require_system_admin(&actor)?;
    let source = state.settings.upsert_knowledge_source(req).await?;
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "settings.knowledge_source_saved",
        Some("knowledge_source"),
        Some(&source.id),
        format!("Saved Knowledge Source '{}'", source.name),
        serde_json::json!({ "kind": source.kind }),
        None,
    )
    .await;
    Ok(Json(serde_json::json!({ "source": source })))
}

async fn delete_knowledge_source(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    require_system_admin(&actor)?;
    let deleted = state.settings.delete_knowledge_source(&id).await?;
    if deleted {
        record_control_audit(
            state.manager.store(),
            Some(&actor),
            "settings.knowledge_source_deleted",
            Some("knowledge_source"),
            Some(&id),
            format!("Deleted Knowledge Source '{id}'"),
            serde_json::json!({}),
            None,
        )
        .await;
    }
    Ok(Json(serde_json::json!({ "deleted": deleted })))
}

async fn test_knowledge_source(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    require_system_admin(&actor)?;
    let result = state.settings.test_knowledge_source(&id).await?;
    Ok(Json(result))
}

// ---------------------------------------------------------------------------
// Headless Native Worker WebSocket Bridge (Phase 11A)
// ---------------------------------------------------------------------------

async fn worker_bridge_ws(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    ws: std::result::Result<WebSocketUpgrade, axum::extract::ws::rejection::WebSocketUpgradeRejection>,
) -> Response {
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

    let Ok(ws) = ws else {
        return (
            StatusCode::UPGRADE_REQUIRED,
            Json(serde_json::json!({ "error": "WebSocket upgrade required" })),
        )
            .into_response();
    };
    ws.on_upgrade(move |socket| handle_worker_bridge_socket(id, socket, attached))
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

    // Send Init as soon as the worker announces Ready (or immediately if first frame isn't Ready)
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

// --- Phase 18: Parallel "Best-of-N" / Model Arena Comparisons ---

#[derive(Debug, Deserialize, Default)]
struct DeleteComparisonQuery {
    #[serde(default)]
    delete_jobs: bool,
}

async fn list_comparisons(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let comparisons = state.manager.list_comparisons(&actor).await?;
    Ok(Json(serde_json::json!({ "comparisons": comparisons })))
}

async fn create_comparison(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Json(req): Json<CreateComparisonRequest>,
) -> Result<(StatusCode, Json<ComparisonDetail>), ApiError> {
    require_create_jobs(&actor)?;
    let detail = state.manager.create_comparison(req, &actor).await?;
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "comparison.created",
        Some("comparison"),
        Some(&detail.comparison.id.to_string()),
        format!(
            "Launched arena comparison '{}' with {} variants",
            detail.comparison.title,
            detail.variants.len()
        ),
        serde_json::json!({
            "variants": detail.variants.len(),
            "repo_path": detail.comparison.repo_path,
        }),
        None,
    )
    .await;
    Ok((StatusCode::CREATED, Json(detail)))
}

async fn get_comparison(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
) -> Result<Json<ComparisonDetail>, ApiError> {
    let detail = state.manager.get_comparison(id, &actor).await?;
    Ok(Json(detail))
}

async fn promote_comparison_winner(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
    Json(req): Json<PromoteWinnerRequest>,
) -> Result<Json<ComparisonDetail>, ApiError> {
    let cleanup = req.cleanup_losers;
    let winner_id = req.winner_job_id;
    let detail = state
        .manager
        .promote_comparison_winner(id, req, &actor)
        .await?;
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "comparison.winner_promoted",
        Some("comparison"),
        Some(&id.to_string()),
        format!(
            "Promoted winner job {} for comparison '{}' (cleanup_losers={})",
            winner_id, detail.comparison.title, cleanup
        ),
        serde_json::json!({
            "winner_job_id": winner_id,
            "cleanup_losers": cleanup,
        }),
        None,
    )
    .await;
    Ok(Json(detail))
}

async fn delete_comparison(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
    Query(query): Query<DeleteComparisonQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let deleted = state
        .manager
        .delete_comparison(id, query.delete_jobs, &actor)
        .await?;
    if deleted {
        record_control_audit(
            state.manager.store(),
            Some(&actor),
            "comparison.deleted",
            Some("comparison"),
            Some(&id.to_string()),
            format!("Deleted comparison (delete_jobs={})", query.delete_jobs),
            serde_json::json!({ "delete_jobs": query.delete_jobs }),
            None,
        )
        .await;
    }
    Ok(Json(serde_json::json!({ "deleted": deleted })))
}

// --- Phase 19: Cost, Usage & Agent Analytics Dashboard + Spend Caps ---

#[derive(Debug, Deserialize, Default)]
struct UsageAnalyticsQueryParams {
    days: Option<u32>,
    repo: Option<String>,
    agent: Option<String>,
    model: Option<String>,
    user_id: Option<Uuid>,
}

async fn compute_usage_analytics(
    state: &AppState,
    actor: &ActorContext,
    q: &UsageAnalyticsQueryParams,
) -> Result<UsageAnalyticsResponse, ApiError> {
    let days = q.days.unwrap_or(30).clamp(1, 365);
    let until = Utc::now();
    let since = until - ChronoDuration::days(i64::from(days));
    let filter = UsageAnalyticsFilter {
        since,
        until,
        days,
        viewer_user_id: actor.user_id,
        is_admin: actor.role.can_manage_system(),
        repo: q
            .repo
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string),
        agent: q
            .agent
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string),
        model: q
            .model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string),
        user_id: q.user_id,
    };

    let buckets = state.manager.store().query_usage_analytics(&filter).await?;
    let monthly_spend = state.manager.get_monthly_spend_status(actor).await?;

    Ok(UsageAnalyticsResponse {
        days,
        since,
        until,
        totals: buckets.totals,
        daily: buckets.daily,
        by_user: buckets.by_user,
        by_repo: buckets.by_repo,
        by_agent: buckets.by_agent,
        by_model: buckets.by_model,
        monthly_spend,
    })
}

async fn get_usage_analytics(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Query(query): Query<UsageAnalyticsQueryParams>,
) -> Result<Json<UsageAnalyticsResponse>, ApiError> {
    let report = compute_usage_analytics(&state, &actor, &query).await?;
    Ok(Json(report))
}

fn analytics_csv_escape(val: &str) -> String {
    if val.contains(',') || val.contains('"') || val.contains('\n') || val.contains('\r') {
        format!("\"{}\"", val.replace('"', "\"\""))
    } else {
        val.to_string()
    }
}

fn render_usage_analytics_csv(report: &UsageAnalyticsResponse) -> String {
    let mut out = String::from(
        "section,key,label,jobs,succeeded,failed,cancelled,success_rate_pct,input_tokens,output_tokens,cost_usd,avg_duration_secs\n",
    );

    for d in &report.daily {
        let terminal = d.succeeded + d.failed + d.cancelled;
        let sr = if terminal == 0 {
            0.0
        } else {
            (d.succeeded as f64 / terminal as f64) * 100.0
        };
        out.push_str(&format!(
            "daily,{},{},{},{},{},{},{:.2},{},{},{:.6},{}\n",
            analytics_csv_escape(&d.day),
            analytics_csv_escape(&d.day),
            d.jobs,
            d.succeeded,
            d.failed,
            d.cancelled,
            sr,
            d.input_tokens,
            d.output_tokens,
            d.cost_usd,
            d.avg_duration_secs
                .map(|v| format!("{v:.2}"))
                .unwrap_or_default()
        ));
    }

    let push_rows = |out: &mut String, section: &str, rows: &[burl_core::UsageBreakdownRow]| {
        for r in rows {
            out.push_str(&format!(
                "{},{},{},{},{},{},{},{:.2},{},{},{:.6},{}\n",
                section,
                analytics_csv_escape(&r.key),
                analytics_csv_escape(&r.label),
                r.jobs,
                r.succeeded,
                r.failed,
                r.cancelled,
                r.success_rate_pct,
                r.input_tokens,
                r.output_tokens,
                r.cost_usd,
                r.avg_duration_secs
                    .map(|v| format!("{v:.2}"))
                    .unwrap_or_default()
            ));
        }
    };

    push_rows(&mut out, "by_user", &report.by_user);
    push_rows(&mut out, "by_repo", &report.by_repo);
    push_rows(&mut out, "by_agent", &report.by_agent);
    push_rows(&mut out, "by_model", &report.by_model);
    out
}

async fn export_usage_analytics_csv(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Query(query): Query<UsageAnalyticsQueryParams>,
) -> Result<Response, ApiError> {
    let report = compute_usage_analytics(&state, &actor, &query).await?;
    let csv = render_usage_analytics_csv(&report);
    let filename = format!("burl-usage-analytics-{}d.csv", report.days);
    let disposition = format!("attachment; filename=\"{filename}\"");
    Ok((
        [
            (header::CONTENT_TYPE, "text/csv; charset=utf-8".to_string()),
            (header::CONTENT_DISPOSITION, disposition),
        ],
        csv,
    )
        .into_response())
}

async fn get_spend_limits(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let limits = state.settings.get_spend_limits().await?;
    let status = state.manager.get_monthly_spend_status(&actor).await?;
    Ok(Json(serde_json::json!({
        "limits": limits,
        "status": status,
    })))
}

async fn update_spend_limits(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Json(req): Json<SpendLimitsConfig>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_system_admin(&actor)?;
    let saved = state.settings.set_spend_limits(req).await?;
    let status = state.manager.get_monthly_spend_status(&actor).await?;
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "settings.spend_limits_updated",
        Some("spend_limits"),
        Some("config"),
        format!(
            "Updated monthly USD spend limits (global={:?}, default_user={:?}, overrides={})",
            saved.global_monthly_usd,
            saved.default_user_monthly_usd,
            saved.per_user_monthly_usd.len()
        ),
        serde_json::json!({
            "global_monthly_usd": saved.global_monthly_usd,
            "default_user_monthly_usd": saved.default_user_monthly_usd,
            "overrides_count": saved.per_user_monthly_usd.len(),
            "warn_threshold_pct": saved.warn_threshold_pct,
        }),
        None,
    )
    .await;
    Ok(Json(serde_json::json!({
        "limits": saved,
        "status": status,
    })))
}

// --- Phase 20: PWA & Mobile Web Push Subscriptions (VAPID) ---

async fn list_my_push_subscriptions(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
) -> Result<Json<PushSubscriptionsResponse>, ApiError> {
    let vapid_public_key = state.webpush.vapid_public_key().await?;
    let subscriptions = state.webpush.list_for_actor(&actor).await?;
    Ok(Json(PushSubscriptionsResponse {
        vapid_public_key,
        subscriptions,
    }))
}

async fn upsert_my_push_subscription(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Json(req): Json<CreatePushSubscriptionRequest>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let subscription = state.webpush.upsert_for_actor(&actor, req).await?;
    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({ "subscription": subscription })),
    ))
}

async fn delete_my_push_subscription(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let deleted = state.webpush.delete_for_actor(&actor, &id).await?;
    Ok(Json(serde_json::json!({ "deleted": deleted })))
}

async fn test_my_push_subscriptions(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
) -> Result<Json<burl_core::TestWebPushResponse>, ApiError> {
    let res = state.webpush.send_test_for_actor(&actor).await?;
    Ok(Json(res))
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
    fn loopback_host_guard_disabled_when_auth_configured() {
        assert!(should_enforce_loopback_host_guard(
            true, false, false, false
        ));
        assert!(!should_enforce_loopback_host_guard(
            true, true, false, false
        ));
        assert!(!should_enforce_loopback_host_guard(
            true, false, true, false
        ));
        assert!(!should_enforce_loopback_host_guard(
            true, false, false, true
        ));
        assert!(!should_enforce_loopback_host_guard(
            false, false, false, false
        ));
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
