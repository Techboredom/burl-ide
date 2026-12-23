use super::middleware::{
    is_request_https, is_websocket_upgrade, load_job_for_view, load_job_for_write,
    rate_limit_middleware,
};
use super::{ApiError, AppState};
use crate::preview::{self, ProxyContext, PREVIEW_SESSION_COOKIE};
use axum::extract::connect_info::ConnectInfo;
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{Extension, FromRequestParts, Path, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::{self as axum_middleware, Next};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::any;
use axum::{Json, Router};
use burl_core::{ActorContext, BurlError};
use std::net::SocketAddr;
use std::sync::Arc;
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Phase 15 + C-01 Hybrid Live App Preview Isolation
// ---------------------------------------------------------------------------

pub(super) async fn list_job_ports(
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
        "isolation_mode": state.preview_policy.isolation_mode(),
        "runner": state.manager.runner_name(),
    })))
}

fn extract_host_without_port(host_header: &str) -> String {
    let trimmed = host_header.trim();
    if let Some(rest) = trimmed.strip_prefix('[') {
        if let Some((addr, _)) = rest.split_once(']') {
            return format!("[{addr}]");
        }
    }
    if let Some((h, p)) = trimmed.rsplit_once(':') {
        if !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) && !h.contains(':') {
            return h.to_string();
        }
    }
    trimmed.to_string()
}

/// Mints a short-lived single-job/port preview ticket and returns the isolated preview URL
/// for `--preview-domain` or `--preview-port` mode, or the same-origin sandboxed URL when
/// neither isolation listener is configured.
pub(super) async fn create_preview_ticket(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path((id, port)): Path<(Uuid, u16)>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let _ = load_job_for_view(&state, &actor, id).await?;
    state.preview_policy.is_port_allowed(port)?;

    let mode = state.preview_policy.isolation_mode();
    if mode == "sandboxed" {
        return Ok(Json(serde_json::json!({
            "mode": mode,
            "url": format!("/api/v1/jobs/{id}/preview/{port}/"),
            "ticket": serde_json::Value::Null,
        })));
    }

    let user_id = actor.user_id.unwrap_or_else(Uuid::nil);
    let ticket = state.preview_tickets.mint_ticket(id, port, user_id);
    let scheme = if is_request_https(&state, &headers, Some(peer)) {
        "https"
    } else {
        "http"
    };

    let url = if let Some(ref domain) = state.preview_policy.preview_domain {
        format!("{scheme}://{id}-{port}.{domain}/?burl_ticket={ticket}")
    } else if let Some(pport) = state.preview_policy.preview_port {
        let host_only = headers
            .get(header::HOST)
            .and_then(|v| v.to_str().ok())
            .filter(|h| !h.trim().is_empty())
            .map(extract_host_without_port)
            .unwrap_or_else(|| "127.0.0.1".to_string());
        format!("{scheme}://{host_only}:{pport}/preview/{id}/{port}/?burl_ticket={ticket}")
    } else {
        format!("/api/v1/jobs/{id}/preview/{port}/")
    };

    Ok(Json(serde_json::json!({
        "mode": mode,
        "url": url,
        "ticket": ticket,
    })))
}

async fn authorize_same_origin_preview(
    state: &AppState,
    actor: &ActorContext,
    id: Uuid,
    is_mutating: bool,
) -> Result<(), ApiError> {
    if is_mutating {
        let _ = load_job_for_write(state, actor, id).await?;
    } else {
        let _ = load_job_for_view(state, actor, id).await?;
    }
    Ok(())
}

pub(super) async fn preview_proxy_root(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path((id, port)): Path<(Uuid, u16)>,
    req: Request,
) -> Result<Response, ApiError> {
    let is_mutating = is_websocket_upgrade(&req)
        || !matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS);
    authorize_same_origin_preview(&state, &actor, id, is_mutating).await?;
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

    dispatch_preview_proxy(state, id, port, String::new(), None, req).await
}

pub(super) async fn preview_proxy_slash(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path((id, port)): Path<(Uuid, u16)>,
    req: Request,
) -> Result<Response, ApiError> {
    let is_mutating = is_websocket_upgrade(&req)
        || !matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS);
    authorize_same_origin_preview(&state, &actor, id, is_mutating).await?;
    dispatch_preview_proxy(state, id, port, String::new(), None, req).await
}

pub(super) async fn preview_proxy_path(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path((id, port, path)): Path<(Uuid, u16, String)>,
    req: Request,
) -> Result<Response, ApiError> {
    let is_mutating = is_websocket_upgrade(&req)
        || !matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS);
    authorize_same_origin_preview(&state, &actor, id, is_mutating).await?;
    dispatch_preview_proxy(state, id, port, path, None, req).await
}

fn attach_preview_security_headers(resp: &mut Response) {
    resp.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    resp.headers_mut().insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
}

async fn dispatch_preview_proxy(
    state: AppState,
    job_id: Uuid,
    port: u16,
    subpath: String,
    base_prefix: Option<String>,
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
    let mut resp = preview::proxy_http_request(
        ProxyContext {
            client: &state.preview_client,
            runner: state.manager.runner().as_ref(),
            policy: &state.preview_policy,
            trusted_auth_header: state.trusted_auth_header.as_deref(),
            job_id,
            port,
            subpath,
            query,
            base_prefix,
        },
        parts.method,
        parts.headers,
        body,
    )
    .await?;
    attach_preview_security_headers(&mut resp);
    Ok(resp)
}

fn extract_query_param(query: Option<&str>, key: &str) -> Option<String> {
    let q = query?;
    for pair in q.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key && !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    None
}

fn strip_query_param(query: Option<&str>, key: &str) -> Option<String> {
    let q = query?;
    let kept: Vec<&str> = q
        .split('&')
        .filter(|pair| {
            let k = pair.split_once('=').map(|(k, _)| k).unwrap_or(pair);
            k != key && !pair.is_empty()
        })
        .collect();
    if kept.is_empty() {
        None
    } else {
        Some(kept.join("&"))
    }
}

fn build_preview_session_cookie(session_tok: &str, cookie_path: &str, secure: bool) -> String {
    let mut cookie = format!(
        "{PREVIEW_SESSION_COOKIE}={session_tok}; Path={cookie_path}; HttpOnly; SameSite=Lax; Max-Age=900"
    );
    if secure {
        cookie.push_str("; Secure");
    }
    cookie
}

async fn handle_isolated_preview(
    state: AppState,
    job_id: Uuid,
    port: u16,
    subpath: String,
    base_prefix: String,
    cookie_path: String,
    req: Request,
) -> Response {
    if let Err(e) = state.preview_policy.is_port_allowed(port) {
        return ApiError(e).into_response();
    }

    let job = match state.manager.store().get_job(job_id).await {
        Ok(Some(j)) => j,
        Ok(None) => return ApiError(BurlError::JobNotFound(job_id)).into_response(),
        Err(e) => return ApiError(e).into_response(),
    };

    let peer = req.extensions().get::<ConnectInfo<SocketAddr>>().map(|ci| ci.0);
    let secure = is_request_https(&state, req.headers(), peer);

    // 1. One-time ticket redemption: exchange `?burl_ticket=<t>` for a scoped `HttpOnly`
    //    `burl_preview_session` cookie and 302 redirect to strip the ticket from the URL/Referer.
    if let Some(ticket) = extract_query_param(req.uri().query(), "burl_ticket") {
        let Some(session_tok) = state.preview_tickets.exchange_ticket(&ticket, job_id, port) else {
            return (
                StatusCode::UNAUTHORIZED,
                Json(serde_json::json!({ "error": "invalid or expired preview ticket" })),
            )
                .into_response();
        };
        let mut redirect_url = req.uri().path().to_string();
        if redirect_url.is_empty() {
            redirect_url = "/".to_string();
        }
        if let Some(remaining_q) = strip_query_param(req.uri().query(), "burl_ticket") {
            redirect_url.push('?');
            redirect_url.push_str(&remaining_q);
        }
        let mut resp = Redirect::to(&redirect_url).into_response();
        if let Ok(val) =
            HeaderValue::from_str(&build_preview_session_cookie(&session_tok, &cookie_path, secure))
        {
            resp.headers_mut().append(header::SET_COOKIE, val);
        }
        resp.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-store"),
        );
        attach_preview_security_headers(&mut resp);
        return resp;
    }

    // 2. Otherwise require a valid scoped `burl_preview_session` cookie (NEVER `burl_session`!).
    let Some(session_tok) = preview::extract_cookie_value(req.headers(), PREVIEW_SESSION_COOKIE)
    else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({
                "error": "preview authentication required; launch preview from Burl"
            })),
        )
            .into_response();
    };
    let Some(user_id) = state
        .preview_tickets
        .verify_session(&session_tok, job_id, port)
    else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({
                "error": "preview session expired or invalid for this job/port"
            })),
        )
            .into_response();
    };

    if user_id != Uuid::nil() {
        match state.manager.store().get_user(user_id).await {
            Ok(Some(user)) => {
                if user.disabled {
                    return (
                        StatusCode::FORBIDDEN,
                        Json(serde_json::json!({ "error": "account is disabled" })),
                    )
                        .into_response();
                }
                if !user
                    .role
                    .can_view_job(job.visibility, job.created_by == Some(user_id))
                {
                    return (
                        StatusCode::FORBIDDEN,
                        Json(serde_json::json!({
                            "error": "you no longer have permission to view this job preview"
                        })),
                    )
                        .into_response();
                }
            }
            Ok(None) => {
                return (
                    StatusCode::UNAUTHORIZED,
                    Json(serde_json::json!({ "error": "account no longer exists" })),
                )
                    .into_response();
            }
            Err(_) => {
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(serde_json::json!({ "error": "unable to verify preview account status" })),
                )
                    .into_response();
            }
        }
    }

    match dispatch_preview_proxy(state, job_id, port, subpath, Some(base_prefix), req).await {
        Ok(resp) => resp,
        Err(err) => err.into_response(),
    }
}

/// Top-level middleware on the main listener that intercepts requests targeting the configured
/// wildcard preview domain (`<job_id>-<port>.<preview_domain>`) and serves them in full origin
/// isolation without ever exposing control-plane APIs or static UI assets.
pub async fn preview_domain_dispatch_middleware(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    let Some(ref preview_domain) = state.preview_policy.preview_domain else {
        return next.run(req).await;
    };
    let Some(host) = req
        .headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
    else {
        return next.run(req).await;
    };
    let Some((job_id, port)) = preview::parse_preview_host(host, preview_domain) else {
        return next.run(req).await;
    };

    let subpath = req.uri().path().trim_start_matches('/').to_string();
    handle_isolated_preview(
        state,
        job_id,
        port,
        subpath,
        String::new(),
        "/".to_string(),
        req,
    )
    .await
}

async fn isolated_preview_port_root(
    State(state): State<AppState>,
    Path((id, port)): Path<(Uuid, u16)>,
    req: Request,
) -> Response {
    // Only redirect bare `/preview/{id}/{port}` -> `/preview/{id}/{port}/` when not redeeming a ticket
    // or when it's a normal GET/HEAD navigation.
    if !is_websocket_upgrade(&req)
        && matches!(*req.method(), Method::GET | Method::HEAD)
        && extract_query_param(req.uri().query(), "burl_ticket").is_none()
    {
        let mut target = format!("/preview/{id}/{port}/");
        if let Some(q) = req.uri().query() {
            target.push('?');
            target.push_str(q);
        }
        return Redirect::temporary(&target).into_response();
    }
    let prefix = format!("/preview/{id}/{port}");
    let cookie_path = format!("/preview/{id}/{port}/");
    handle_isolated_preview(state, id, port, String::new(), prefix, cookie_path, req).await
}

async fn isolated_preview_port_slash(
    State(state): State<AppState>,
    Path((id, port)): Path<(Uuid, u16)>,
    req: Request,
) -> Response {
    let prefix = format!("/preview/{id}/{port}");
    let cookie_path = format!("/preview/{id}/{port}/");
    handle_isolated_preview(state, id, port, String::new(), prefix, cookie_path, req).await
}

async fn isolated_preview_port_path(
    State(state): State<AppState>,
    Path((id, port, path)): Path<(Uuid, u16, String)>,
    req: Request,
) -> Response {
    let prefix = format!("/preview/{id}/{port}");
    let cookie_path = format!("/preview/{id}/{port}/");
    handle_isolated_preview(state, id, port, path, prefix, cookie_path, req).await
}

async fn preview_port_not_found() -> impl IntoResponse {
    (
        StatusCode::NOT_FOUND,
        Json(serde_json::json!({ "error": "isolated preview route not found" })),
    )
}

/// Dedicated HTTP router bound on `--preview-port` (`BURL_PREVIEW_PORT`).
/// Exposes ONLY `/preview/{id}/{port}/...` authenticated via single-job preview tickets/cookies
/// so control-plane APIs and UI routes are completely unreachable from the preview origin.
pub fn preview_port_router(state: AppState) -> Router {
    Router::new()
        .route("/preview/{id}/{port}", any(isolated_preview_port_root))
        .route("/preview/{id}/{port}/", any(isolated_preview_port_slash))
        .route("/preview/{id}/{port}/{*path}", any(isolated_preview_port_path))
        .fallback(preview_port_not_found)
        .route_layer(axum_middleware::from_fn_with_state(
            state.clone(),
            rate_limit_middleware,
        ))
        .with_state(state)
}
