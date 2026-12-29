use super::middleware::{
    extract_client_ip, is_request_https, require_system_admin, require_user_admin,
    resolve_bearer_actor,
};
use super::{ApiError, AppState};
use crate::auth::{
    build_clear_oidc_state_cookie, build_clear_session_cookie, build_oidc_state_cookie,
    build_session_cookie, extract_cookie, generate_pat, generate_random_token, hash_password_async,
    hash_token, record_control_audit, verify_password_async, verify_password_dummy_async,
    OIDC_STATE_COOKIE_NAME, SESSION_COOKIE_NAME,
};
use crate::ldap::authenticate_ldap;
use crate::settings::UpsertLdapConfigRequest;
use std::sync::atomic::Ordering;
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

#[derive(Deserialize)]
pub(super) struct PasswordLoginRequest {
    username: String,
    password: String,
}

/// Authenticates a user using either a local database password or LDAP directory credentials
/// and establishes an `HttpOnly` browser session cookie.
pub(super) async fn password_login(
    State(state): State<AppState>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(req): Json<PasswordLoginRequest>,
) -> Result<Response, ApiError> {
    let identifier = req.username.trim();
    if identifier.is_empty() || req.password.is_empty() {
        return Err(ApiError(BurlError::Unauthorized(
            "username and password are required".to_string(),
        )));
    }

    let store = state.manager.store();
    let ip = extract_client_ip(&state, &headers, Some(peer));

    let (ldap_cfg, _) = state.settings.resolve_ldap_config().await?;
    let ldap_usable = ldap_cfg.is_usable();

    // 1. Check local database credentials first when the account has a local password hash.
    if let Some((user, Some(hash))) = store.get_user_credentials(identifier).await? {
        if !hash.trim().is_empty() {
            let ok = verify_password_async(req.password.clone(), hash).await;
            if !ok {
                record_control_audit(
                    store,
                    None,
                    "auth.login_failed",
                    Some("user"),
                    Some(&user.id.to_string()),
                    format!("Failed local password login for '{}'", user.username),
                    serde_json::json!({ "method": "local" }),
                    ip,
                )
                .await;
                return Err(ApiError(BurlError::Unauthorized(
                    "invalid username or password".to_string(),
                )));
            }
            if user.disabled {
                return Err(ApiError(BurlError::Forbidden(
                    "your account has been disabled by an administrator".to_string(),
                )));
            }

            let _ = store.touch_user_last_login(user.id).await;
            let session_tok = create_browser_session(&state, user.id, &headers, ip.clone()).await?;
            let session_actor = ActorContext::from_user(&user, AuthMethod::SessionCookie);
            record_control_audit(
                store,
                Some(&session_actor),
                "auth.local_login",
                Some("user"),
                Some(&user.id.to_string()),
                format!(
                    "Local password login for '{}' (role={})",
                    user.username, user.role
                ),
                serde_json::json!({ "role": user.role }),
                ip,
            )
            .await;

            let secure = is_request_https(&state, &headers, Some(peer));
            let cookie = build_session_cookie(&session_tok, state.session_ttl_secs, secure);
            let mut resp = (
                StatusCode::OK,
                Json(serde_json::json!({ "user": session_actor, "auth_source": "local" })),
            )
                .into_response();
            if let Ok(val) = HeaderValue::from_str(&cookie) {
                resp.headers_mut().append(header::SET_COOKIE, val);
            }
            return Ok(resp);
        }
    }

    // 2. Fall back to LDAP directory authentication when enabled.
    if ldap_usable {
        match authenticate_ldap(&ldap_cfg, identifier, &req.password).await {
            Ok(ldap_user) => {
                let user = store
                    .upsert_ldap_user(
                        &ldap_user.dn,
                        &ldap_user.username,
                        &ldap_user.display_name,
                        ldap_user.email.as_deref(),
                        ldap_user.mapped_role,
                        ldap_cfg.default_role,
                    )
                    .await?;
                if user.disabled {
                    return Err(ApiError(BurlError::Forbidden(
                        "your account has been disabled by an administrator".to_string(),
                    )));
                }

                let session_tok =
                    create_browser_session(&state, user.id, &headers, ip.clone()).await?;
                let session_actor = ActorContext::from_user(&user, AuthMethod::SessionCookie);
                record_control_audit(
                    store,
                    Some(&session_actor),
                    "auth.ldap_login",
                    Some("user"),
                    Some(&user.id.to_string()),
                    format!(
                        "LDAP login for '{}' (role={})",
                        user.username, user.role
                    ),
                    serde_json::json!({
                        "ldap_dn": ldap_user.dn,
                        "groups": ldap_user.groups,
                        "role": user.role,
                    }),
                    ip,
                )
                .await;

                let secure = is_request_https(&state, &headers, Some(peer));
                let cookie = build_session_cookie(&session_tok, state.session_ttl_secs, secure);
                let mut resp = (
                    StatusCode::OK,
                    Json(serde_json::json!({ "user": session_actor, "auth_source": "ldap" })),
                )
                    .into_response();
                if let Ok(val) = HeaderValue::from_str(&cookie) {
                    resp.headers_mut().append(header::SET_COOKIE, val);
                }
                return Ok(resp);
            }
            Err(e) => {
                warn!(username = %identifier, error = %e, "LDAP authentication failed");
                record_control_audit(
                    store,
                    None,
                    "auth.login_failed",
                    None,
                    None,
                    format!("Failed LDAP login attempt for '{identifier}'"),
                    serde_json::json!({ "method": "ldap" }),
                    ip,
                )
                .await;
                return Err(ApiError(BurlError::Unauthorized(
                    "invalid username or password".to_string(),
                )));
            }
        }
    }

    // Equalize response timing when local username does not exist.
    verify_password_dummy_async(req.password).await;
    record_control_audit(
        store,
        None,
        "auth.login_failed",
        None,
        None,
        format!("Failed password login attempt for '{identifier}'"),
        serde_json::json!({ "method": "local" }),
        ip,
    )
    .await;
    Err(ApiError(BurlError::Unauthorized(
        "invalid username or password".to_string(),
    )))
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
    let store = state.manager.store();
    let ldap_enabled = state.settings.ldap_enabled().await;
    let has_pw_users = store.has_password_users().await.unwrap_or(false);
    let local_auth_enabled = state.local_auth_enabled || has_pw_users;
    let persisted = match actor.user_id {
        Some(uid) => store.get_user(uid).await.ok().flatten(),
        None => None,
    };
    Json(serde_json::json!({
        "user": actor,
        "auth_source": persisted.as_ref().map(|u| u.auth_source.as_str()).unwrap_or("local"),
        "has_password": persisted.as_ref().map(|u| u.has_password).unwrap_or(false),
        "permissions": {
            "can_create_jobs": actor.role.can_create_jobs(),
            "can_manage_system": actor.role.can_manage_system(),
            "can_manage_users": actor.role.can_manage_users(),
        },
        "auth_required": state.auth_required(),
        "oidc_enabled": state.oidc.is_some(),
        "oidc_provider_name": state.oidc.as_ref().map(|o| o.config().provider_name.as_str()),
        "local_auth_enabled": local_auth_enabled,
        "ldap_enabled": ldap_enabled,
        "password_login_enabled": local_auth_enabled || ldap_enabled,
    }))
}

#[derive(Deserialize)]
pub(super) struct ChangeMyPasswordRequest {
    current_password: String,
    new_password: String,
}

pub(super) async fn change_my_password(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(req): Json<ChangeMyPasswordRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let Some(user_id) = actor.user_id else {
        return Err(ApiError(BurlError::InvalidState(
            "current identity is not backed by a persisted user account".to_string(),
        )));
    };
    let store = state.manager.store();
    let Some((user, existing_hash)) = store.get_user_credentials(&actor.username).await? else {
        return Err(ApiError(BurlError::NotFound("user not found".to_string())));
    };
    if user.id != user_id {
        return Err(ApiError(BurlError::Forbidden("account mismatch".to_string())));
    }
    if user.auth_source != "local" && existing_hash.is_none() {
        return Err(ApiError(BurlError::InvalidState(format!(
            "passwords for '{}' accounts are managed by your identity provider",
            user.auth_source
        ))));
    }
    if let Some(hash) = existing_hash.filter(|h| !h.trim().is_empty()) {
        if !verify_password_async(req.current_password, hash).await {
            return Err(ApiError(BurlError::Forbidden(
                "current password is incorrect".to_string(),
            )));
        }
    }
    let next_hash = hash_password_async(req.new_password).await?;
    store
        .set_user_password_hash(user_id, Some(&next_hash))
        .await?;
    state.password_auth_active.store(true, Ordering::SeqCst);

    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        store,
        Some(&actor),
        "user.password_changed",
        Some("user"),
        Some(&user_id.to_string()),
        format!("User '{}' updated their password", user.username),
        serde_json::json!({}),
        ip,
    )
    .await;
    Ok(Json(serde_json::json!({ "ok": true })))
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
    thinking_token_budget: Option<u32>,
    orchestrator_model: Option<String>,
    orchestrator_thinking_token_budget: Option<u32>,
    #[serde(default)]
    system_prompt: Option<String>,
    #[serde(default)]
    system_prompt_replace: bool,
    #[serde(default)]
    auto_spawn_jobs: bool,
    #[serde(default)]
    auto_spawn_max_depth: Option<u32>,
    #[serde(default)]
    auto_spawn_max_children: Option<u32>,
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
        thinking_token_budget: req.thinking_token_budget.filter(|&b| b > 0),
        orchestrator_model: req
            .orchestrator_model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string),
        orchestrator_thinking_token_budget: req
            .orchestrator_thinking_token_budget
            .filter(|&b| b > 0),
        system_prompt: req
            .system_prompt
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string),
        system_prompt_replace: req.system_prompt_replace,
        auto_spawn_jobs: req.auto_spawn_jobs,
        auto_spawn_max_depth: req.auto_spawn_max_depth,
        auto_spawn_max_children: req.auto_spawn_max_children,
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
    /// Optional password for local database login (min 8 chars).
    password: Option<String>,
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
    let password_hash = match req.password.filter(|p| !p.is_empty()) {
        Some(raw_pw) => Some(hash_password_async(raw_pw).await?),
        None => None,
    };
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
        auth_source: "local".to_string(),
        oidc_subject: None,
        oidc_issuer: None,
        ldap_dn: None,
        has_password: password_hash.is_some(),
        disabled: false,
        created_at: Utc::now(),
        last_login_at: None,
    };
    store
        .create_user_with_password(&user, password_hash.as_deref())
        .await?;
    if password_hash.is_some() {
        state.password_auth_active.store(true, Ordering::SeqCst);
    }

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

#[derive(Deserialize)]
pub(super) struct AdminSetPasswordRequest {
    password: Option<String>,
    #[serde(default)]
    clear: bool,
}

pub(super) async fn admin_set_user_password(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(id): Path<Uuid>,
    Json(req): Json<AdminSetPasswordRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_user_admin(&actor)?;
    let store = state.manager.store();
    let existing = store
        .get_user(id)
        .await?
        .ok_or_else(|| BurlError::NotFound(format!("user {id} not found")))?;

    if existing.auth_source != "local" && !req.clear {
        return Err(ApiError(BurlError::InvalidState(format!(
            "cannot set a local password on '{}' user '{}'",
            existing.auth_source, existing.username
        ))));
    }

    let next_hash = if req.clear {
        None
    } else {
        let raw = req.password.unwrap_or_default();
        Some(hash_password_async(raw).await?)
    };

    let updated = store
        .set_user_password_hash(id, next_hash.as_deref())
        .await?;
    if next_hash.is_some() {
        state.password_auth_active.store(true, Ordering::SeqCst);
    }
    // Revoke existing sessions on password change/clear so stolen cookies cannot persist.
    let _ = store.delete_user_sessions(id).await;

    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        store,
        Some(&actor),
        if req.clear {
            "user.password_cleared"
        } else {
            "user.password_reset"
        },
        Some("user"),
        Some(&id.to_string()),
        if req.clear {
            format!("Cleared local password for '{}'", updated.username)
        } else {
            format!("Reset local password for '{}'", updated.username)
        },
        serde_json::json!({ "username": updated.username, "cleared": req.clear }),
        ip,
    )
    .await;

    Ok(Json(serde_json::json!({ "user": updated })))
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct DeleteUserQuery {
    #[serde(default)]
    purge_data: bool,
}

pub(super) async fn delete_user(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(id): Path<Uuid>,
    Query(query): Query<DeleteUserQuery>,
) -> Result<StatusCode, ApiError> {
    require_user_admin(&actor)?;
    if actor.user_id == Some(id) {
        return Err(ApiError(BurlError::InvalidState(
            "cannot delete your own account".to_string(),
        )));
    }
    let store = state.manager.store();
    let existing = store
        .get_user(id)
        .await?
        .ok_or_else(|| BurlError::NotFound(format!("user {id} not found")))?;

    if existing.role == Role::Admin && !existing.disabled {
        let active_admins = store
            .list_users()
            .await?
            .into_iter()
            .filter(|u| u.role == Role::Admin && !u.disabled)
            .count();
        if active_admins <= 1 {
            return Err(ApiError(BurlError::InvalidState(
                "cannot delete the last active Admin user".to_string(),
            )));
        }
    }

    // Cancel any active jobs owned by the deleted user so orphaned sandboxes/Pods don't keep running.
    let mut cancelled_jobs = 0usize;
    let mut purged_private_jobs = 0usize;
    let mut purged_private_projects = 0usize;
    let mut purged_private_pipelines = 0usize;
    let mut purged_private_comparisons = 0usize;
    let mut purged_git_credentials = 0usize;
    if let Ok(jobs) = store.list_jobs().await {
        let mut private_job_ids = Vec::new();
        for job in jobs.into_iter().filter(|j| j.created_by == Some(id)) {
            if job.status.is_active() && state.manager.cancel_job(job.id).await.is_ok() {
                cancelled_jobs += 1;
            }
            if query.purge_data && job.visibility == burl_core::JobVisibility::Private {
                private_job_ids.push(job.id);
            }
        }
        for job_id in private_job_ids {
            // Wait briefly if a just-cancelled job is still transitioning to Cancelled.
            for _ in 0..10 {
                match store.get_job(job_id).await {
                    Ok(Some(j)) if j.status.is_active() => {
                        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                    }
                    _ => break,
                }
            }
            if state.manager.delete_job(job_id).await.is_ok() {
                purged_private_jobs += 1;
            }
        }
    }

    let mut purge_report = None;
    if query.purge_data {
        if let Ok(projects) = store.list_projects().await {
            for proj in projects.into_iter().filter(|p| {
                p.created_by == Some(id) && p.visibility == burl_core::JobVisibility::Private
            }) {
                if store.delete_project(proj.id).await.unwrap_or(false) {
                    purged_private_projects += 1;
                }
            }
        }
        if let Ok(pipelines) = store.list_pipelines().await {
            for pipe in pipelines.into_iter().filter(|p| {
                p.created_by == Some(id) && p.visibility == burl_core::JobVisibility::Private
            }) {
                if store.delete_pipeline(pipe.id).await.unwrap_or(false) {
                    purged_private_pipelines += 1;
                }
            }
        }
        if let Ok(comparisons) = store.list_comparisons().await {
            for cmp in comparisons.into_iter().filter(|c| {
                c.created_by == Some(id) && c.visibility == burl_core::JobVisibility::Private
            }) {
                if store.delete_comparison(cmp.id).await.unwrap_or(false) {
                    purged_private_comparisons += 1;
                }
            }
        }
        purged_git_credentials = state.settings.purge_user_git_credentials(id).await;
        // Purge personal provider account settings stored under `user:<id>:*`
        if let Ok(rows) = store
            .list_settings(crate::provider_auth::NS_PROVIDER_ACCOUNTS)
            .await
        {
            let prefix = format!("user:{id}:");
            for (k, _) in rows {
                if k.starts_with(&prefix) {
                    let _ = store
                        .delete_setting(crate::provider_auth::NS_PROVIDER_ACCOUNTS, &k)
                        .await;
                }
            }
        }
        let layout = state.layout.clone();
        if let Ok(Ok(rep)) = tokio::task::spawn_blocking(move || layout.purge_user_data(id)).await {
            purge_report = Some(rep);
        }
    }

    let _ = store.delete_user_sessions(id).await;
    store.delete_user(id).await?;

    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        store,
        Some(&actor),
        "user.deleted",
        Some("user"),
        Some(&id.to_string()),
        format!(
            "Deleted user '{}' (source={}, purge_data={})",
            existing.username, existing.auth_source, query.purge_data
        ),
        serde_json::json!({
            "username": existing.username,
            "role": existing.role,
            "auth_source": existing.auth_source,
            "purge_data": query.purge_data,
            "cancelled_jobs": cancelled_jobs,
            "purged_private_jobs": purged_private_jobs,
            "purged_private_projects": purged_private_projects,
            "purged_private_pipelines": purged_private_pipelines,
            "purged_private_comparisons": purged_private_comparisons,
            "purged_git_credentials": purged_git_credentials,
            "disk_purge": purge_report,
        }),
        ip,
    )
    .await;

    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------------------
// LDAP Directory Settings & Connection Test (Admin)
// ---------------------------------------------------------------------------

pub(super) async fn get_ldap_settings(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_user_admin(&actor)?;
    let cfg = state.settings.get_ldap_config_public().await?;
    Ok(Json(serde_json::json!({ "ldap": cfg })))
}

pub(super) async fn upsert_ldap_settings(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(req): Json<UpsertLdapConfigRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_user_admin(&actor)?;
    let saved = state.settings.upsert_ldap_config(req).await?;
    if saved.enabled {
        state.password_auth_active.store(true, Ordering::SeqCst);
    }

    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "settings.ldap_updated",
        Some("ldap"),
        Some("default"),
        format!(
            "Updated LDAP directory settings (enabled={}, url={})",
            saved.enabled, saved.url
        ),
        serde_json::json!({
            "enabled": saved.enabled,
            "url": saved.url,
            "start_tls": saved.start_tls,
        }),
        ip,
    )
    .await;

    Ok(Json(serde_json::json!({ "ldap": saved })))
}

#[derive(Deserialize, Default)]
pub(super) struct TestLdapSettingsRequest {
    #[serde(default)]
    config: Option<UpsertLdapConfigRequest>,
    #[serde(default)]
    test_username: Option<String>,
}

pub(super) async fn test_ldap_settings(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Json(req): Json<TestLdapSettingsRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_user_admin(&actor)?;
    let result = state
        .settings
        .test_ldap(req.config, req.test_username.as_deref())
        .await?;
    Ok(Json(serde_json::json!({ "result": result })))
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
