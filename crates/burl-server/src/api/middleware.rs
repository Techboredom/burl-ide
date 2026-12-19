use super::{ApiError, AppState};
use crate::auth::{
    build_clear_session_cookie, extract_cookie, hash_token, is_https_request, SESSION_COOKIE_NAME,
};
use crate::preview;
use crate::workspace::GitAuthor;
use axum::extract::connect_info::ConnectInfo;
use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Json;
use burl_core::{constant_time_eq, ActorContext, AuthMethod, BurlError, Job, Role};
use std::net::SocketAddr;
use tracing::warn;
use uuid::Uuid;

pub(super) fn is_websocket_upgrade(req: &Request) -> bool {
    req.headers()
        .get(header::UPGRADE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("websocket"))
}

pub(super) fn is_loopback_authority(authority: &str) -> bool {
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
pub(super) fn should_enforce_loopback_host_guard(
    is_loopback_bind: bool,
    has_auth_token: bool,
    has_trusted_auth_header: bool,
    has_oidc: bool,
) -> bool {
    is_loopback_bind && !has_auth_token && !has_trusted_auth_header && !has_oidc
}

/// Strict same-origin / explicit allowlist check (no wildcard cross-port loopback bypass).
pub(super) fn origin_is_allowed(
    origin: &str,
    host_header: Option<&str>,
    allowed_origins: &[String],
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

    let Some(rest) = origin_trimmed
        .strip_prefix("http://")
        .or_else(|| origin_trimmed.strip_prefix("https://"))
    else {
        return false;
    };

    // An HTTP `Origin` header must contain only `scheme://authority` with no path, query, fragment, or userinfo.
    if rest.is_empty()
        || rest.contains('/')
        || rest.contains('?')
        || rest.contains('#')
        || rest.contains('@')
    {
        return false;
    }

    if let Some(host) = host_header.map(str::trim).filter(|h| !h.is_empty()) {
        if rest.eq_ignore_ascii_case(host) {
            return true;
        }
    }

    false
}

/// Protects local dev mode and authenticated sessions against DNS rebinding,
/// cross-site WebSocket hijacking (CSWSH), and drive-by cross-origin requests.
pub(super) async fn origin_and_host_guard(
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
        state.oidc.is_some()
            || state.local_auth_enabled
            || state
                .password_auth_active
                .load(std::sync::atomic::Ordering::Relaxed),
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
        if !origin_is_allowed(origin_val, host_header, &state.allowed_origins) {
            warn!(origin = %origin_val, host = ?host_header, "blocked cross-origin API/WebSocket request");
            return (
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({ "error": "forbidden: cross-origin request rejected" })),
            )
                .into_response();
        }
    } else {
        // 3. Even if `Origin` was stripped, reject browser `Sec-Fetch-Site: cross-site` or `same-site`
        // (distinct subdomain/port) on state-changing requests or WS upgrades.
        let is_sensitive = is_websocket_upgrade(&req)
            || matches!(
                *req.method(),
                Method::POST | Method::PUT | Method::DELETE | Method::PATCH
            );
        if is_sensitive {
            let is_foreign_site = req
                .headers()
                .get("sec-fetch-site")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|s| {
                    s.eq_ignore_ascii_case("cross-site") || s.eq_ignore_ascii_case("same-site")
                });
            if is_foreign_site {
                warn!("blocked cross-site/same-site browser request via Sec-Fetch-Site");
                return (
                    StatusCode::FORBIDDEN,
                    Json(serde_json::json!({ "error": "forbidden: cross-site request rejected" })),
                )
                    .into_response();
            }
        }
    }

    // 4. Preview iframe isolation (defense-in-depth for same-origin sandbox fallback):
    // prevent code running inside a job's live preview iframe from calling control-plane APIs
    // or another job's preview proxy.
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

fn rate_limit_exceeded_response(retry_after_secs: u64) -> Response {
    let mut resp = (
        StatusCode::TOO_MANY_REQUESTS,
        Json(serde_json::json!({
            "error": "rate limit exceeded",
            "retry_after_secs": retry_after_secs,
        })),
    )
        .into_response();
    if let Ok(val) = HeaderValue::from_str(&retry_after_secs.to_string()) {
        resp.headers_mut().insert(header::RETRY_AFTER, val);
    }
    resp
}

pub(super) async fn rate_limit_middleware(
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
                return rate_limit_exceeded_response(decision.retry_after_secs);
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

/// Always-on tighter rate limiter for unauthenticated auth, OIDC, webhook, and worker-bridge routes,
/// even when global `--rate-limit-rps` is disabled (`0`).
pub(super) async fn auth_rate_limit_middleware(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    state.metrics.inc_http_request();

    let mut remaining_header: Option<HeaderValue> = None;
    if let Some(ci) = req.extensions().get::<ConnectInfo<SocketAddr>>() {
        let client_ip = state
            .auth_rate_limiter
            .extract_client_ip(ci.0.ip(), req.headers());
        let decision = state.auth_rate_limiter.check(client_ip);
        if !decision.allowed {
            state.metrics.inc_http_rate_limited();
            return rate_limit_exceeded_response(decision.retry_after_secs);
        }
        remaining_header = HeaderValue::from_str(&decision.remaining.to_string()).ok();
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

pub(super) fn extract_client_ip(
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

pub(super) fn is_request_https(
    state: &AppState,
    headers: &HeaderMap,
    peer: Option<SocketAddr>,
) -> bool {
    let peer_is_trusted_proxy = peer.is_some_and(|p| state.rate_limiter.is_trusted_proxy(p.ip()));
    is_https_request(headers, state.public_url.as_deref(), peer_is_trusted_proxy)
}

pub(super) async fn resolve_bearer_actor(state: &AppState, raw_token: &str) -> Option<ActorContext> {
    let store = state.manager.store();

    // 1. Personal Access Token (`burl_pat_...` or any stored PAT hash)
    let token_hash = hash_token(raw_token);
    if let Ok(Some((pat, user))) = store.resolve_api_token_by_hash(&token_hash).await {
        if !user.disabled {
            return Some(ActorContext::from_user_with_scopes(
                &user,
                AuthMethod::ApiToken,
                pat.scopes,
            ));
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
                Ok(_) => return None,
                Err(_) => ActorContext::synthetic_admin(AuthMethod::StaticToken),
            };
            return Some(actor);
        }
    }

    None
}

/// Maps an HTTP method + API path (stripped or full) to the required PAT scope.
pub(super) fn required_scope_for_request(method: &Method, raw_path: &str) -> (&'static str, bool) {
    let path = raw_path.strip_prefix("/api/v1").unwrap_or(raw_path);
    let is_http_write = !matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS);
    let is_interactive_ws =
        path.ends_with("/terminal") || path.contains("/lsp/") || path.ends_with("/cli-login/ws");
    let is_write = is_http_write || is_interactive_ws;

    let scope = if path.starts_with("/users")
        || path.starts_with("/forge")
        || path.starts_with("/notifications")
        || path.starts_with("/audit/events")
    {
        if is_write {
            "admin:write"
        } else {
            "admin:read"
        }
    } else if path.starts_with("/settings/git-credentials")
        || path.starts_with("/settings/provider-accounts")
    {
        if is_write {
            "settings:write"
        } else {
            "settings:read"
        }
    } else if path.starts_with("/settings") {
        if is_write {
            "admin:write"
        } else {
            "admin:read"
        }
    } else if path.starts_with("/me/tokens") {
        if is_write {
            "tokens:write"
        } else {
            "tokens:read"
        }
    } else if path.starts_with("/pipelines")
        || path.starts_with("/pipeline-runs")
        || path.starts_with("/artifacts")
    {
        if is_write {
            "pipelines:write"
        } else {
            "pipelines:read"
        }
    } else if path.starts_with("/audit") {
        "audit:read"
    } else if path.starts_with("/analytics") {
        "analytics:read"
    } else if path.starts_with("/metrics") {
        "metrics:read"
    } else if is_write {
        "jobs:write"
    } else {
        "jobs:read"
    };

    (scope, is_write)
}

pub(super) fn check_actor_scope(
    actor: &ActorContext,
    method: &Method,
    path: &str,
) -> Result<(), String> {
    if actor.scopes.is_none() {
        return Ok(());
    }
    let (required, is_write) = required_scope_for_request(method, path);
    if actor.has_scope(required) {
        return Ok(());
    }
    let is_privileged_domain =
        required.starts_with("admin:") || required.starts_with("tokens:");
    if !is_write && !is_privileged_domain && actor.has_scope("read") {
        return Ok(());
    }
    if !is_privileged_domain && actor.has_scope("write") {
        return Ok(());
    }
    Err(format!(
        "forbidden: Personal Access Token lacks required scope '{required}'"
    ))
}

pub(super) async fn auth_middleware(
    State(state): State<AppState>,
    mut req: Request,
    next: Next,
) -> Response {
    let store = state.manager.store();
    let mut resolved: Option<ActorContext> = None;
    let mut had_stale_session_cookie = false;

    // 1. Session cookie (`burl_session`, HttpOnly)
    if let Some(cookie_tok) = extract_cookie(req.headers(), SESSION_COOKIE_NAME) {
        let hash = hash_token(&cookie_tok);
        match store.resolve_session_by_hash(&hash).await {
            Ok(Some((_session, user))) => {
                if !user.disabled {
                    resolved = Some(ActorContext::from_user(&user, AuthMethod::SessionCookie));
                } else {
                    had_stale_session_cookie = true;
                }
            }
            Ok(None) => {
                had_stale_session_cookie = true;
            }
            Err(err) => {
                // Transient DB error: return 503 without clearing the user's valid cookie.
                tracing::warn!(error = %err, "database error while resolving session cookie");
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(serde_json::json!({
                        "error": "authentication store temporarily unavailable"
                    })),
                )
                    .into_response();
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
            Ok(_) => {
                return (
                    StatusCode::FORBIDDEN,
                    Json(serde_json::json!({ "error": "local account is disabled" })),
                )
                    .into_response();
            }
            Err(_) => ActorContext::synthetic_admin(AuthMethod::Loopback),
        };
        resolved = Some(actor);
    }

    let Some(actor) = resolved else {
        let mut resp = (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "unauthorized" })),
        )
            .into_response();
        resp.headers_mut().insert(
            header::HeaderName::from_static("x-burl-auth-required"),
            HeaderValue::from_static("1"),
        );
        if had_stale_session_cookie {
            resp.headers_mut().insert(
                header::HeaderName::from_static("x-burl-session"),
                HeaderValue::from_static("expired"),
            );
            let peer = req.extensions().get::<ConnectInfo<SocketAddr>>().map(|c| c.0);
            let secure = is_request_https(&state, req.headers(), peer);
            if let Ok(val) = HeaderValue::from_str(&build_clear_session_cookie(secure)) {
                resp.headers_mut().append(header::SET_COOKIE, val);
            }
        }
        return resp;
    };

    if let Err(msg) = check_actor_scope(&actor, req.method(), req.uri().path()) {
        return (StatusCode::FORBIDDEN, Json(serde_json::json!({ "error": msg }))).into_response();
    }

    req.extensions_mut().insert(actor);
    next.run(req).await
}

// ---------------------------------------------------------------------------
// RBAC & Ownership Helpers
// ---------------------------------------------------------------------------

pub(super) fn actor_git_author(actor: &ActorContext) -> GitAuthor {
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

pub(super) fn require_create_jobs(actor: &ActorContext) -> Result<(), ApiError> {
    if actor.role.can_create_jobs() {
        Ok(())
    } else {
        Err(ApiError(BurlError::Forbidden(format!(
            "role '{}' cannot create jobs",
            actor.role
        ))))
    }
}

pub(super) fn require_system_admin(actor: &ActorContext) -> Result<(), ApiError> {
    if actor.role.can_manage_system() {
        Ok(())
    } else {
        Err(ApiError(BurlError::Forbidden(format!(
            "role '{}' cannot manage team settings or view control-plane audit logs",
            actor.role
        ))))
    }
}

pub(super) fn require_user_admin(actor: &ActorContext) -> Result<(), ApiError> {
    if actor.role.can_manage_users() {
        Ok(())
    } else {
        Err(ApiError(BurlError::Forbidden(format!(
            "role '{}' cannot manage users or RBAC role assignments (Admin required)",
            actor.role
        ))))
    }
}

pub(super) fn actor_can_view_job(actor: &ActorContext, job: &Job) -> bool {
    actor
        .role
        .can_view_job(job.visibility, actor.owns_job(job.created_by))
}

pub(super) async fn load_job_for_view(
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

pub(super) async fn load_job_for_write(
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

pub(super) async fn load_job_for_approve_or_halt(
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
