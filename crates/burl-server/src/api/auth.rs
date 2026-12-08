use super::middleware::{
    extract_client_ip, is_request_https, require_system_admin, require_user_admin,
    resolve_bearer_actor,
};
use super::{ApiError, AppState};
use crate::auth::{
    build_clear_oidc_state_cookie, build_clear_session_cookie, build_oidc_state_cookie,
    build_session_cookie, extract_cookie, generate_pat, generate_random_token, hash_token,
    record_control_audit, OIDC_STATE_COOKIE_NAME, SESSION_COOKIE_NAME,
};
use axum::extract::connect_info::ConnectInfo;
use axum::extract::{Extension, Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::Json;
use burl_core::{
    ActorContext, AgentKind, AuthMethod, BurlError, CreatePushSubscriptionRequest, JobVisibility,
    PushSubscriptionsResponse, Role, SessionRecord, User, UserJobTemplate,
};
use chrono::{Duration as ChronoDuration, Utc};
use serde::Deserialize;
use std::net::SocketAddr;
use tracing::warn;
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Phase 9A / 9C: OIDC SSO, Session Cookie Login & Logout
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default)]
pub(super) struct OidcLoginQuery {
    return_to: Option<String>,
}

/// Strictly validates a post-login UI redirect target to prevent open redirects,
/// CRLF/control-character injection, path traversal, and accidental redirection into `/api/`.
pub(super) fn sanitize_return_to(raw: Option<&str>) -> String {
    let Some(s) = raw.map(str::trim) else {
        return "/".to_string();
    };
    if s.is_empty()
        || s.len() > 512
        || !s.starts_with('/')
        || s.starts_with("//")
        || s.starts_with("/\\")
        || s.contains('\\')
        || s.contains("..")
        || s.chars().any(|c| c.is_control())
    {
        return "/".to_string();
    }
    let lower = s.to_ascii_lowercase();
    if lower == "/api" || lower.starts_with("/api/") {
        return "/".to_string();
    }
    s.to_string()
}

fn compute_oidc_redirect_uri(
    state: &AppState,
    headers: &HeaderMap,
    peer: Option<SocketAddr>,
) -> Result<String, ApiError> {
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
    let scheme = if is_request_https(state, headers, peer) {
        "https"
    } else {
        "http"
    };
    Ok(format!("{scheme}://{host}/api/v1/auth/oidc/callback"))
}

pub(super) async fn oidc_login(
    State(state): State<AppState>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Query(query): Query<OidcLoginQuery>,
) -> Result<Response, ApiError> {
    let Some(oidc) = &state.oidc else {
        return Err(ApiError(BurlError::InvalidRequest(
            "OIDC SSO is not configured on this server".to_string(),
        )));
    };
    let redirect_uri = compute_oidc_redirect_uri(&state, &headers, Some(peer))?;
    let return_to = sanitize_return_to(query.return_to.as_deref());
    let (authorize_url, state_token) = oidc.start_login(redirect_uri, Some(return_to)).await?;
    let secure = is_request_https(&state, &headers, Some(peer));
    let cookie = build_oidc_state_cookie(&state_token, secure);

    let mut resp = Redirect::temporary(&authorize_url).into_response();
    if let Ok(val) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().append(header::SET_COOKIE, val);
    }
    Ok(resp)
}

#[derive(Deserialize, Default)]
pub(super) struct OidcCallbackQuery {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

pub(super) async fn oidc_callback(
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
    let secure = is_request_https(&state, &headers, Some(peer));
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
pub(super) struct TokenLoginRequest {
    token: String,
}

pub(super) async fn token_login(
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

    // Prevent scope escalation: a restricted-scope PAT (e.g. `jobs:read`) must not be exchanged
    // for a full-privilege browser session cookie.
    if let Some(ref scopes) = actor.scopes {
        let has_full_scope = scopes.iter().any(|raw_s| {
            let s = raw_s.trim().to_ascii_lowercase();
            matches!(s.as_str(), "*" | "all" | "full" | "admin")
        });
        if !has_full_scope {
            return Err(ApiError(BurlError::Forbidden(
                "restricted-scope Personal Access Tokens cannot establish a full browser session"
                    .to_string(),
            )));
        }
    }

    let Some(user_id) = actor.user_id else {
        return Err(ApiError(BurlError::Unauthorized(
            "token does not map to a persisted user".to_string(),
        )));
    };

    let session_tok = create_browser_session(&state, user_id, &headers, ip.clone()).await?;

    let mut session_actor = actor.clone();
    session_actor.auth_method = AuthMethod::SessionCookie;
    session_actor.scopes = None;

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

    let secure = is_request_https(&state, &headers, Some(peer));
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

pub(super) async fn logout(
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

    let secure = is_request_https(&state, &headers, Some(peer));
    let mut resp = (StatusCode::OK, Json(serde_json::json!({ "ok": true }))).into_response();
    if let Ok(val) = HeaderValue::from_str(&build_clear_session_cookie(secure)) {
        resp.headers_mut().append(header::SET_COOKIE, val);
    }
    resp
}

// ---------------------------------------------------------------------------
// Phase 9A / 9B: Self-Service Profile, PATs, Per-User Templates, Users & Audit
// ---------------------------------------------------------------------------

pub(super) async fn get_me(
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

pub(super) async fn list_my_tokens(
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
pub(super) struct CreatePatRequest {
    name: String,
    #[serde(default)]
    scopes: Vec<String>,
    /// Optional lifetime in days (omit for non-expiring token).
    expires_in_days: Option<i64>,
}

pub(super) async fn create_my_token(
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

    let scopes = if req.scopes.is_empty() {
        vec!["*".to_string()]
    } else {
        req.scopes
            .into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
    };
    if scopes.is_empty() {
        return Err(ApiError(BurlError::InvalidRequest(
            "at least one valid scope is required".to_string(),
        )));
    }

    // Prevent scope escalation when creating a new PAT using an existing scoped PAT.
    if actor.scopes.is_some() {
        for s in &scopes {
            if !actor.has_scope(s) {
                return Err(ApiError(BurlError::Forbidden(format!(
                    "cannot mint a Personal Access Token with scope '{s}' not held by caller"
                ))));
            }
        }
    }

    let (plaintext, prefix, token_hash) = generate_pat()?;
    let id = Uuid::new_v4();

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
        serde_json::json!({ "prefix": prefix, "scopes": scopes, "expires_at": expires_at }),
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

pub(super) async fn revoke_my_token(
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
        return Err(ApiError(BurlError::NotFound(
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

pub(super) async fn list_my_templates(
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
pub(super) struct UpsertTemplateRequest {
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

pub(super) async fn upsert_my_template(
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

pub(super) async fn delete_my_template(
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

pub(super) async fn list_users(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_system_admin(&actor)?;
    let users = state.manager.store().list_users().await?;
    Ok(Json(serde_json::json!({ "users": users })))
}

#[derive(Deserialize)]
pub(super) struct CreateUserRequest {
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

pub(super) async fn create_user(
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
pub(super) struct UpdateUserRoleRequest {
    role: Option<Role>,
    disabled: Option<bool>,
}

pub(super) async fn update_user_role(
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
        .ok_or_else(|| BurlError::NotFound(format!("user {id} not found")))?;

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
pub(super) struct ControlAuditQuery {
    action: Option<String>,
    actor: Option<String>,
    limit: Option<i64>,
}

pub(super) async fn list_control_plane_audit_events(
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
// Phase 20: PWA & Mobile Web Push Subscriptions (VAPID)
// ---------------------------------------------------------------------------

pub(super) async fn list_my_push_subscriptions(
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

pub(super) async fn upsert_my_push_subscription(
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

pub(super) async fn delete_my_push_subscription(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let deleted = state.webpush.delete_for_actor(&actor, &id).await?;
    Ok(Json(serde_json::json!({ "deleted": deleted })))
}

pub(super) async fn test_my_push_subscriptions(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
) -> Result<Json<burl_core::TestWebPushResponse>, ApiError> {
    let res = state.webpush.send_test_for_actor(&actor).await?;
    Ok(Json(res))
}
