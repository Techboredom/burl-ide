use super::middleware::{extract_client_ip, require_system_admin};
use super::{ApiError, AppState};
use crate::auth::record_control_audit;
use crate::nodes::generate_node_token;
use axum::body::Bytes;
use axum::extract::connect_info::ConnectInfo;
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{Extension, Path, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use burl_core::{
    node_allows_user, normalize_assigned_users, normalize_queue_list, normalize_runner_tags,
    sha256_hex, ActorContext, BurlError, CreateRunnerNodeRequest, RunnerNode, RunnerNodeStatus,
    UpdateRunnerNodeRequest,
};
use chrono::Utc;
use std::net::SocketAddr;
use std::path::Path as FsPath;
use std::sync::Arc;
use tokio::process::Command;
use uuid::Uuid;

fn extract_bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer ").or_else(|| v.strip_prefix("bearer ")))
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// `GET /api/v1/nodes` — Lists enrolled compute nodes visible to the caller (admins see all;
/// non-admins see shared nodes plus nodes exclusively assigned to them).
pub(super) async fn list_nodes(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let mut nodes = state.node_fleet.list_nodes_with_live_state().await?;
    if !actor.role.can_manage_system() {
        nodes.retain(|n| {
            node_allows_user(&n.assigned_users, actor.user_id, Some(&actor.username))
        });
        let my_uid = actor.user_id.map(|u| u.to_string());
        let my_uname = actor.username.as_str();
        for n in &mut nodes {
            n.assigned_users.retain(|u| {
                my_uid.as_deref().is_some_and(|id| u.eq_ignore_ascii_case(id))
                    || u.eq_ignore_ascii_case(my_uname)
            });
        }
    }
    Ok(Json(serde_json::json!({ "nodes": nodes })))
}

/// `POST /api/v1/nodes` — Enrolls a new remote compute node and returns a one-time `burl_node_...` token (Admin only).
pub(super) async fn create_node(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(req): Json<CreateRunnerNodeRequest>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    require_system_admin(&actor)?;

    let name = req.name.trim();
    if name.is_empty() || name.len() > 64 {
        return Err(ApiError(BurlError::InvalidRequest(
            "node name must be between 1 and 64 characters".to_string(),
        )));
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(ApiError(BurlError::InvalidRequest(
            "node name may only contain letters, digits, '-', '_', and '.'".to_string(),
        )));
    }

    let tags = normalize_runner_tags(&req.tags);
    let assigned_queues = normalize_queue_list(&req.assigned_queues);
    let assigned_users = normalize_assigned_users(&req.assigned_users);
    let max_concurrency = req.max_concurrency.clamp(1, 128);
    let (raw_token, token_hash, token_prefix) = generate_node_token()?;
    state.node_fleet.redactor().register_secret(&raw_token);

    let node = RunnerNode {
        id: Uuid::new_v4(),
        name: name.to_string(),
        token_prefix,
        tags,
        assigned_queues,
        assigned_users,
        executor: "local".to_string(),
        max_concurrency,
        draining: false,
        status: RunnerNodeStatus::Offline,
        active_jobs: 0,
        os: None,
        arch: None,
        hostname: None,
        version: None,
        container_cli: None,
        available_agents: Vec::new(),
        last_heartbeat_at: None,
        created_at: Utc::now(),
    };

    state
        .manager
        .store()
        .create_runner_node(&node, &token_hash)
        .await?;

    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "node.created",
        Some("runner_node"),
        Some(&node.id.to_string()),
        format!("Enrolled compute node '{}'", node.name),
        serde_json::json!({
            "tags": node.tags,
            "assigned_queues": node.assigned_queues,
            "assigned_users": node.assigned_users,
            "max_concurrency": node.max_concurrency,
        }),
        ip,
    )
    .await;

    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({
            "node": node,
            "token": raw_token,
        })),
    ))
}

/// `PATCH /api/v1/nodes/{id}` — Updates tags, concurrency, name, or draining state (Admin only).
pub(super) async fn update_node(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(id): Path<Uuid>,
    Json(req): Json<UpdateRunnerNodeRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_system_admin(&actor)?;

    let clean_name = if let Some(raw_name) = req.name.as_deref() {
        let trimmed = raw_name.trim();
        if trimmed.is_empty() || trimmed.len() > 64 {
            return Err(ApiError(BurlError::InvalidRequest(
                "node name must be between 1 and 64 characters".to_string(),
            )));
        }
        if !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        {
            return Err(ApiError(BurlError::InvalidRequest(
                "node name may only contain letters, digits, '-', '_', and '.'".to_string(),
            )));
        }
        Some(trimmed.to_string())
    } else {
        None
    };

    let clean_tags = req.tags.as_ref().map(|t| normalize_runner_tags(t));
    let clean_queues = req
        .assigned_queues
        .as_ref()
        .map(|q| normalize_queue_list(q));
    let clean_users = req
        .assigned_users
        .as_ref()
        .map(|u| normalize_assigned_users(u));
    let clean_concurrency = req.max_concurrency.map(|c| c.clamp(1, 128));

    let clean_req = UpdateRunnerNodeRequest {
        name: clean_name,
        tags: clean_tags,
        assigned_queues: clean_queues,
        assigned_users: clean_users,
        max_concurrency: clean_concurrency,
        draining: req.draining,
    };

    let updated = state
        .manager
        .store()
        .update_runner_node(id, &clean_req)
        .await?;

    state.node_fleet.sync_node_config(&updated).await;
    let _ = state
        .manager
        .store()
        .publish_control_command(&burl_store::ControlCommand::RunnerNodeUpdated { node_id: id })
        .await;

    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "node.updated",
        Some("runner_node"),
        Some(&updated.id.to_string()),
        format!(
            "Updated compute node '{}' (draining={})",
            updated.name, updated.draining
        ),
        serde_json::json!({
            "tags": updated.tags,
            "assigned_queues": updated.assigned_queues,
            "assigned_users": updated.assigned_users,
            "max_concurrency": updated.max_concurrency,
            "draining": updated.draining,
        }),
        ip,
    )
    .await;

    // Return enriched live view
    let live_list = state.node_fleet.list_nodes_with_live_state().await?;
    let live = live_list
        .into_iter()
        .find(|n| n.id == id)
        .unwrap_or(updated);
    Ok(Json(serde_json::json!({ "node": live })))
}

/// `DELETE /api/v1/nodes/{id}` — Revokes and disconnects a compute node (Admin only).
pub(super) async fn delete_node(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(id): Path<Uuid>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_system_admin(&actor)?;

    let existing = state
        .manager
        .store()
        .get_runner_node(id)
        .await?
        .ok_or_else(|| BurlError::NotFound(format!("compute node {id} not found")))?;

    state.node_fleet.disconnect_node(id).await;
    let _ = state
        .manager
        .store()
        .publish_control_command(&burl_store::ControlCommand::RunnerNodeDeleted { node_id: id })
        .await;
    state.manager.store().delete_runner_node(id).await?;

    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "node.deleted",
        Some("runner_node"),
        Some(&id.to_string()),
        format!("Revoked and removed compute node '{}'", existing.name),
        serde_json::json!({ "name": existing.name }),
        ip,
    )
    .await;

    Ok(Json(serde_json::json!({ "deleted": true, "id": id })))
}

/// `GET /api/v1/nodes/connect` — Outbound WebSocket endpoint authenticated by a `burl_node_...` bearer token.
pub(super) async fn node_connect_ws(
    State(state): State<AppState>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let raw_token = extract_bearer(&headers)
        .ok_or_else(|| BurlError::Unauthorized("missing node bearer token".to_string()))?;
    if !raw_token.starts_with("burl_node_") {
        return Err(ApiError(BurlError::Unauthorized(
            "invalid node token format".to_string(),
        )));
    }
    let token_hash = sha256_hex(raw_token.as_bytes());
    let node = state
        .manager
        .store()
        .resolve_runner_node_by_token_hash(&token_hash)
        .await?
        .ok_or_else(|| BurlError::Unauthorized("invalid or revoked node token".to_string()))?;

    let fleet = Arc::clone(&state.node_fleet);
    let shutdown = state.shutdown_token.clone();
    Ok(ws.on_upgrade(move |socket| fleet.handle_node_ws(node, socket, shutdown)))
}

/// `GET /api/v1/nodes/jobs/{id}/bundle` — Packages a job's local/project Git repo as a `.bundle` for a remote compute node.
pub(super) async fn download_job_bundle(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(job_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    let raw_token = extract_bearer(&headers)
        .ok_or_else(|| BurlError::Unauthorized("missing job bundle token".to_string()))?;
    if !state.settings.verify_job_bundle_token(job_id, raw_token) {
        return Err(ApiError(BurlError::Unauthorized(
            "invalid job bundle token".to_string(),
        )));
    }

    let job = state
        .manager
        .store()
        .get_job(job_id)
        .await?
        .ok_or(BurlError::JobNotFound(job_id))?;

    let src = FsPath::new(&job.repo_path);
    if !src.is_dir() {
        return Err(ApiError(BurlError::InvalidState(format!(
            "source repository '{}' is not a directory on the control plane",
            job.repo_path
        ))));
    }

    // Ensure the directory is a valid git repo with at least one commit (for uploaded Projects this is always true).
    if !src.join(".git").exists() {
        return Err(ApiError(BurlError::InvalidState(format!(
            "source path '{}' is not a git repository",
            job.repo_path
        ))));
    }

    let tmp_bundle = std::env::temp_dir().join(format!("burl-dl-{}-{}.bundle", job_id, Uuid::new_v4()));
    let out = Command::new("git")
        .args([
            "bundle",
            "create",
            &tmp_bundle.display().to_string(),
            "HEAD",
            "--branches",
        ])
        .current_dir(src)
        .output()
        .await
        .map_err(|e| BurlError::Runner(format!("failed running git bundle create: {e}")))?;

    if !out.status.success() {
        let _ = tokio::fs::remove_file(&tmp_bundle).await;
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(ApiError(BurlError::Runner(format!(
            "git bundle create failed for '{}': {}",
            job.repo_path,
            stderr.trim()
        ))));
    }

    let bytes = tokio::fs::read(&tmp_bundle)
        .await
        .map_err(|e| BurlError::Runner(format!("failed reading git bundle: {e}")))?;
    let _ = tokio::fs::remove_file(&tmp_bundle).await;

    let mut resp = (StatusCode::OK, bytes).into_response();
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    Ok(resp)
}

/// `POST /api/v1/nodes/jobs/{id}/bundle` — Receives a `.bundle` uploaded from a remote compute node
/// and unpacks it into `<data-dir>/node-workspaces/<job_id>` so diffs, file viewing, and Apply-to-Project
/// remain available on the control plane even after the node disconnects.
pub(super) async fn upload_job_bundle(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(job_id): Path<Uuid>,
    body: Bytes,
) -> Result<Json<serde_json::Value>, ApiError> {
    let raw_token = extract_bearer(&headers)
        .ok_or_else(|| BurlError::Unauthorized("missing job bundle token".to_string()))?;
    if !state.settings.verify_job_bundle_token(job_id, raw_token) {
        return Err(ApiError(BurlError::Unauthorized(
            "invalid job bundle token".to_string(),
        )));
    }
    if body.is_empty() {
        return Err(ApiError(BurlError::InvalidRequest(
            "empty git bundle upload".to_string(),
        )));
    }

    let job = state
        .manager
        .store()
        .get_job(job_id)
        .await?
        .ok_or(BurlError::JobNotFound(job_id))?;

    let tmp_bundle =
        std::env::temp_dir().join(format!("burl-ul-{}-{}.bundle", job_id, Uuid::new_v4()));
    tokio::fs::write(&tmp_bundle, &body)
        .await
        .map_err(|e| BurlError::Runner(format!("failed saving uploaded bundle: {e}")))?;

    let mirror_dir = state.node_fleet.node_workspace_mirror_dir(job_id);
    if let Some(parent) = mirror_dir.parent() {
        let _ = tokio::fs::create_dir_all(parent).await;
    }
    let stage_dir = mirror_dir.with_extension("staging");
    if stage_dir.exists() {
        let _ = tokio::fs::remove_dir_all(&stage_dir).await;
    }

    let clone_out = Command::new("git")
        .args([
            "clone",
            &tmp_bundle.display().to_string(),
            &stage_dir.display().to_string(),
        ])
        .output()
        .await
        .map_err(|e| BurlError::Runner(format!("failed cloning uploaded git bundle: {e}")))?;

    if !clone_out.status.success() {
        let _ = tokio::fs::remove_file(&tmp_bundle).await;
        let _ = tokio::fs::remove_dir_all(&stage_dir).await;
        let stderr = String::from_utf8_lossy(&clone_out.stderr);
        return Err(ApiError(BurlError::Runner(format!(
            "failed unpacking uploaded git bundle: {}",
            stderr.trim()
        ))));
    }

    // Checkout the job's branch if present in the bundle.
    if let Some(branch) = job
        .worktree_branch
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let _ = Command::new("git")
            .args(["checkout", branch])
            .current_dir(&stage_dir)
            .output()
            .await;
    }

    // If the bundle carried a working-tree snapshot (`refs/burl/worktree-snapshot`),
    // materialize those uncommitted edits into the mirror's working tree without moving HEAD.
    let fetch_snap = Command::new("git")
        .args([
            "fetch",
            &tmp_bundle.display().to_string(),
            "refs/burl/worktree-snapshot:refs/burl/worktree-snapshot",
        ])
        .current_dir(&stage_dir)
        .output()
        .await;
    if fetch_snap.is_ok_and(|o| o.status.success()) {
        let _ = Command::new("git")
            .args(["read-tree", "--reset", "-u", "refs/burl/worktree-snapshot"])
            .current_dir(&stage_dir)
            .output()
            .await;
        let _ = Command::new("git")
            .args(["reset", "--mixed", "HEAD"])
            .current_dir(&stage_dir)
            .output()
            .await;
        let _ = Command::new("git")
            .args(["update-ref", "-d", "refs/burl/worktree-snapshot"])
            .current_dir(&stage_dir)
            .output()
            .await;
    }

    let _ = tokio::fs::remove_file(&tmp_bundle).await;

    if mirror_dir.exists() {
        let _ = tokio::fs::remove_dir_all(&mirror_dir).await;
    }
    tokio::fs::rename(&stage_dir, &mirror_dir)
        .await
        .map_err(|e| BurlError::Runner(format!("failed finalizing workspace mirror: {e}")))?;

    Ok(Json(serde_json::json!({
        "ok": true,
        "bytes": body.len(),
    })))
}
