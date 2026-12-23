use super::middleware::require_create_jobs;
use super::{ApiError, AppState};
use crate::workspace::{self, MkdirRequest, RenamePathRequest, WriteFileRequest};
use axum::extract::{Extension, Query, State};
use axum::Json;
use burl_core::{is_sensitive_home_credential_path, ActorContext, BurlError};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Deserialize)]
pub(super) struct HomePathQuery {
    #[serde(default)]
    path: String,
}

#[derive(Debug, Serialize)]
pub struct UserHomeStorageInfo {
    pub home_enabled: bool,
    pub ephemeral_job_home: bool,
    pub mount_path: &'static str,
    pub scope: &'static str,
    pub used_bytes: u64,
    pub file_count: usize,
    pub total_used_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quota_bytes: Option<u64>,
    pub multi_user_mode: bool,
    pub local_sandbox: &'static str,
    pub runner: &'static str,
    pub default_visibility: &'static str,
}

fn resolve_actor_home_dir(state: &AppState, actor: &ActorContext) -> Result<(PathBuf, &'static str), ApiError> {
    if let Some(uid) = actor.user_id {
        let dir = state.layout.ensure_user_home(uid)?;
        Ok((dir, "personal"))
    } else if actor.role.can_manage_system() {
        let dir = state.layout.shared_home_dir();
        burl_core::ensure_private_dir(&dir)?;
        burl_core::prepare_home_subdirs(&dir)?;
        Ok((dir, "shared"))
    } else {
        Err(ApiError(BurlError::Forbidden(
            "virtual home drive requires a persisted user account".to_string(),
        )))
    }
}

fn ensure_not_sensitive_credential(rel_path: &str) -> Result<(), ApiError> {
    if is_sensitive_home_credential_path(rel_path) {
        return Err(ApiError(BurlError::Forbidden(
            "provider OAuth credential files are protected; manage them in Settings → Provider Accounts"
                .to_string(),
        )));
    }
    Ok(())
}

pub(super) async fn get_my_storage(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
) -> Result<Json<UserHomeStorageInfo>, ApiError> {
    let (_, scope) = resolve_actor_home_dir(&state, &actor)?;
    let layout = state.layout.clone();
    let uid = actor.user_id;
    let (used_bytes, file_count, total_used_bytes) = tokio::task::spawn_blocking(move || match uid {
        Some(id) => {
            let (home_b, home_f) = layout.measure_user_home_usage(id);
            let (tot_b, _) = layout.measure_user_total_usage(id);
            (home_b, home_f, tot_b)
        }
        None => (0, 0, 0),
    })
    .await
    .unwrap_or((0, 0, 0));

    Ok(Json(UserHomeStorageInfo {
        home_enabled: true,
        ephemeral_job_home: state.ephemeral_job_home,
        mount_path: "/home/burl",
        scope,
        used_bytes,
        file_count,
        total_used_bytes,
        quota_bytes: state.max_user_storage_bytes,
        multi_user_mode: state.multi_user_mode,
        local_sandbox: state.manager.local_sandbox_kind(),
        runner: state.manager.runner_name(),
        default_visibility: state.default_visibility.as_str(),
    }))
}

pub(super) async fn list_home_files(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Query(query): Query<HomePathQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (home_dir, scope) = resolve_actor_home_dir(&state, &actor)?;
    let mut entries = workspace::list_directory(&home_dir, &query.path)?;
    entries.retain(|e| !is_sensitive_home_credential_path(&e.path));
    Ok(Json(serde_json::json!({
        "scope": scope,
        "mount_path": "/home/burl",
        "path": if query.path.trim().is_empty() { "." } else { query.path.trim() },
        "entries": entries,
    })))
}

pub(super) async fn read_home_file(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Query(query): Query<HomePathQuery>,
) -> Result<Json<workspace::FileContentResponse>, ApiError> {
    ensure_not_sensitive_credential(&query.path)?;
    let (home_dir, _) = resolve_actor_home_dir(&state, &actor)?;
    let res = workspace::read_workspace_file(&home_dir, &query.path)?;
    Ok(Json(res))
}

pub(super) async fn write_home_file(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Json(req): Json<WriteFileRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_create_jobs(&actor)?;
    ensure_not_sensitive_credential(&req.path)?;
    if let (Some(uid), Some(quota)) = (actor.user_id, state.max_user_storage_bytes) {
        let layout = state.layout.clone();
        let extra = req.content.len() as u64;
        tokio::task::spawn_blocking(move || layout.check_user_quota(uid, extra, Some(quota)))
            .await
            .map_err(|e| BurlError::Runner(format!("quota check task failed: {e}")))??;
    }
    let (home_dir, _) = resolve_actor_home_dir(&state, &actor)?;
    workspace::write_workspace_file(&home_dir, &req)?;
    Ok(Json(serde_json::json!({ "ok": true, "path": req.path })))
}

pub(super) async fn mkdir_home(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Json(req): Json<MkdirRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_create_jobs(&actor)?;
    ensure_not_sensitive_credential(&req.path)?;
    let (home_dir, _) = resolve_actor_home_dir(&state, &actor)?;
    let created = workspace::create_directory(&home_dir, &req.path)?;
    Ok(Json(serde_json::json!({ "ok": true, "path": created })))
}

pub(super) async fn rename_home_path(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Json(req): Json<RenamePathRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_create_jobs(&actor)?;
    ensure_not_sensitive_credential(&req.from)?;
    ensure_not_sensitive_credential(&req.to)?;
    let (home_dir, _) = resolve_actor_home_dir(&state, &actor)?;
    workspace::rename_path(&home_dir, &req)?;
    Ok(Json(
        serde_json::json!({ "ok": true, "from": req.from, "to": req.to }),
    ))
}

pub(super) async fn delete_home_file(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Query(query): Query<HomePathQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_create_jobs(&actor)?;
    ensure_not_sensitive_credential(&query.path)?;
    let (home_dir, _) = resolve_actor_home_dir(&state, &actor)?;
    workspace::delete_path(&home_dir, &query.path)?;
    Ok(Json(serde_json::json!({ "ok": true, "path": query.path })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sensitive_home_credential_files_are_protected() {
        assert!(ensure_not_sensitive_credential(".claude/.credentials.json").is_err());
        assert!(ensure_not_sensitive_credential(".codex/auth.json").is_err());
        assert!(ensure_not_sensitive_credential(".gemini/oauth_creds.json").is_err());
        assert!(ensure_not_sensitive_credential(".local/share/opencode/auth.json").is_err());
        assert!(ensure_not_sensitive_credential(".pi/agent/auth.json").is_err());
        assert!(ensure_not_sensitive_credential(".config/github-copilot/hosts.json").is_err());

        assert!(ensure_not_sensitive_credential(".gitconfig").is_ok());
        assert!(ensure_not_sensitive_credential(".bashrc").is_ok());
        assert!(ensure_not_sensitive_credential("notes/todo.md").is_ok());
    }
}
