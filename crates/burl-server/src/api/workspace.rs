use super::middleware::{
    actor_git_author, extract_client_ip, load_job_for_view, load_job_for_write,
    require_create_jobs,
};
use super::{ApiError, AppState};
use crate::auth::record_control_audit;
use crate::forge::{self, ForgeRemoteInfo};
use crate::lsp;
use crate::manager::WorkspaceTarget;
use crate::repos::{self, CloneRepoRequest};
use crate::workspace::{
    self, GitCheckoutRequest, GitCommitRequest, GitCreatePrRequest, GitDiscardRequest,
    GitPathRequest, MkdirRequest, RenamePathRequest, WriteFileRequest,
};
use axum::extract::connect_info::ConnectInfo;
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{Extension, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::Json;
use burl_core::{ActorContext, BurlError, NoticeLevel};
use serde::Deserialize;
use std::net::SocketAddr;
use std::sync::Arc;
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Workspace Files & Git Endpoints (Local, K8s Shared PVC, and K8s pods/exec)
// ---------------------------------------------------------------------------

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
pub(super) struct PathQuery {
    #[serde(default)]
    path: String,
}

pub(super) async fn list_files(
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

pub(super) async fn list_file_index(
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

pub(super) async fn read_file(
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

pub(super) async fn write_file(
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

pub(super) async fn git_status(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
) -> Result<Json<workspace::GitStatusResponse>, ApiError> {
    let _ = load_job_for_view(&state, &actor, id).await?;
    let target = state.manager.resolve_job_workspace_target(id).await?;
    Ok(Json(
        workspace::git_status(workspace_exec(&target, &state)).await?,
    ))
}

#[derive(Deserialize)]
pub(super) struct OptionalPathQuery {
    path: Option<String>,
}

pub(super) async fn git_diff(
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

pub(super) async fn git_commit(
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

pub(super) async fn git_push(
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

pub(super) async fn git_forge_info(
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

pub(super) async fn git_create_pr(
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
                    actor.display_name, title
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

// ---------------------------------------------------------------------------
// Phase 7B: Workspace Search, File CRUD & Expanded Git
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub(super) struct SearchQuery {
    #[serde(default)]
    q: String,
    #[serde(default = "workspace::default_search_limit")]
    limit: usize,
}

pub(super) async fn search_files(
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

pub(super) async fn mkdir_workspace(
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

pub(super) async fn rename_workspace_path(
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

pub(super) async fn delete_workspace_file(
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

pub(super) async fn git_stage(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
    Json(req): Json<GitPathRequest>,
) -> Result<Json<workspace::GitActionResponse>, ApiError> {
    let _ = load_job_for_write(&state, &actor, id).await?;
    let target = state.manager.resolve_job_workspace_target(id).await?;
    Ok(Json(
        workspace::git_stage(workspace_exec(&target, &state), &req).await?,
    ))
}

pub(super) async fn git_unstage(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
    Json(req): Json<GitPathRequest>,
) -> Result<Json<workspace::GitActionResponse>, ApiError> {
    let _ = load_job_for_write(&state, &actor, id).await?;
    let target = state.manager.resolve_job_workspace_target(id).await?;
    Ok(Json(
        workspace::git_unstage(workspace_exec(&target, &state), &req).await?,
    ))
}

pub(super) async fn git_discard(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
    Json(req): Json<GitDiscardRequest>,
) -> Result<Json<workspace::GitActionResponse>, ApiError> {
    let _ = load_job_for_write(&state, &actor, id).await?;
    let target = state.manager.resolve_job_workspace_target(id).await?;
    Ok(Json(
        workspace::git_discard(workspace_exec(&target, &state), &req).await?,
    ))
}

pub(super) async fn git_branches(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
) -> Result<Json<workspace::GitBranchesResponse>, ApiError> {
    let _ = load_job_for_view(&state, &actor, id).await?;
    let target = state.manager.resolve_job_workspace_target(id).await?;
    Ok(Json(
        workspace::git_branches(workspace_exec(&target, &state)).await?,
    ))
}

pub(super) async fn git_checkout(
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

pub(super) async fn git_fetch(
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

pub(super) async fn git_pull(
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
pub(super) struct GitLogQuery {
    #[serde(default = "default_git_log_limit")]
    limit: usize,
}

fn default_git_log_limit() -> usize {
    30
}

pub(super) async fn git_log(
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

// ---------------------------------------------------------------------------
// Phase 7B: Managed Repositories
// ---------------------------------------------------------------------------

pub(super) async fn list_repos(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
) -> Json<serde_json::Value> {
    let effective_default = state.manager.effective_default_repo_path().await;
    let user_repos = actor.user_id.map(|uid| state.layout.user_repos_dir(uid));
    let repos = repos::discover_repos_for_user(
        &state.layout.shared_repos_dir(),
        user_repos.as_deref(),
        state.manager.allowed_repo_roots(),
        &effective_default,
    )
    .await;
    Json(serde_json::json!({ "repos": repos }))
}

pub(super) async fn clone_repo(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Json(req): Json<CloneRepoRequest>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    require_create_jobs(&actor)?;
    let use_shared = if req.shared {
        if !actor.role.can_manage_system() {
            return Err(ApiError(BurlError::Forbidden(
                "only Admin or Operator roles can clone into shared team repositories".to_string(),
            )));
        }
        true
    } else {
        !state.multi_user_mode || actor.user_id.is_none()
    };

    let target_dir = if use_shared {
        state.layout.shared_repos_dir()
    } else {
        let uid = actor.user_id.expect("checked above");
        if let Some(quota) = state.max_user_storage_bytes {
            let layout = state.layout.clone();
            tokio::task::spawn_blocking(move || layout.check_user_quota(uid, 0, Some(quota)))
                .await
                .map_err(|e| BurlError::Runner(format!("quota check task failed: {e}")))??;
        }
        let d = state.layout.user_repos_dir(uid);
        burl_core::ensure_private_dir(&d)?;
        d
    };

    let auth = state
        .settings
        .resolve_git_auth_for_user(Some(&req.url), req.credential_id.as_deref(), actor.user_id)
        .await?;
    let mut repo = repos::clone_or_fetch_repo(
        &target_dir,
        &req.url,
        req.name.as_deref(),
        auth.as_ref(),
    )
    .await?;
    repo.scope = if use_shared {
        "shared".to_string()
    } else {
        "personal".to_string()
    };
    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({ "repo": repo })),
    ))
}

async fn resolve_repo_path(
    state: &AppState,
    actor: &ActorContext,
    repo_id: &str,
) -> Result<(repos::RepoSummary, std::path::PathBuf), ApiError> {
    let effective_default = state.manager.effective_default_repo_path().await;
    let user_repos = actor.user_id.map(|uid| state.layout.user_repos_dir(uid));
    let summary = repos::resolve_repo_by_id_for_user(
        &state.layout.shared_repos_dir(),
        user_repos.as_deref(),
        state.manager.allowed_repo_roots(),
        &effective_default,
        repo_id,
    )
    .await?;
    let path = std::path::PathBuf::from(&summary.path);
    Ok((summary, path))
}

pub(super) async fn delete_repo(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(repo_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    require_create_jobs(&actor)?;
    let mut deleted = false;
    if let Some(uid) = actor.user_id {
        let user_dir = state.layout.user_repos_dir(uid);
        if repos::delete_cached_repo(&user_dir, &repo_id).await? {
            deleted = true;
        }
    }
    if !deleted {
        if state.multi_user_mode && !actor.role.can_manage_system() {
            return Err(ApiError(BurlError::Forbidden(
                "only Admin or Operator roles can delete shared cached repositories".to_string(),
            )));
        }
        deleted = repos::delete_cached_repo(&state.layout.shared_repos_dir(), &repo_id).await?;
    }
    if !deleted {
        return Err(BurlError::InvalidRequest(format!(
            "managed cached repository '{repo_id}' not found"
        ))
        .into());
    }
    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "repo.deleted",
        Some("repo"),
        Some(&repo_id),
        format!("Removed cached repository '{repo_id}'"),
        serde_json::json!({ "repo_id": repo_id }),
        ip,
    )
    .await;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn repo_list_files(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(repo_id): Path<String>,
    Query(query): Query<PathQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (_, ws) = resolve_repo_path(&state, &actor, &repo_id).await?;
    let entries = workspace::list_directory(&ws, &query.path)?;
    Ok(Json(serde_json::json!({
        "path": if query.path.trim().is_empty() { "." } else { query.path.trim() },
        "entries": entries,
    })))
}

pub(super) async fn repo_list_file_index(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(repo_id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (_, ws) = resolve_repo_path(&state, &actor, &repo_id).await?;
    let files = tokio::task::spawn_blocking(move || workspace::list_file_index(&ws))
        .await
        .map_err(|e| BurlError::Runner(format!("file index task failed: {e}")))??;
    Ok(Json(serde_json::json!({ "files": files })))
}

pub(super) async fn repo_read_file(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(repo_id): Path<String>,
    Query(query): Query<PathQuery>,
) -> Result<Json<workspace::FileContentResponse>, ApiError> {
    let (_, ws) = resolve_repo_path(&state, &actor, &repo_id).await?;
    let res = workspace::read_workspace_file(&ws, &query.path)?;
    Ok(Json(res))
}

pub(super) async fn repo_write_file(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(repo_id): Path<String>,
    Json(req): Json<WriteFileRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_create_jobs(&actor)?;
    let (_, ws) = resolve_repo_path(&state, &actor, &repo_id).await?;
    if let Some(quota) = state.max_user_storage_bytes {
        if let burl_core::ManagedPathOwner::User(uid) = state.layout.owner_of_path(&ws) {
            let layout = state.layout.clone();
            let extra = req.content.len() as u64;
            tokio::task::spawn_blocking(move || layout.check_user_quota(uid, extra, Some(quota)))
                .await
                .map_err(|e| BurlError::Runner(format!("quota check task failed: {e}")))??;
        }
    }
    workspace::write_workspace_file(&ws, &req)?;
    Ok(Json(serde_json::json!({ "ok": true, "path": req.path })))
}

pub(super) async fn repo_search_files(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(repo_id): Path<String>,
    Query(query): Query<SearchQuery>,
) -> Result<Json<workspace::WorkspaceSearchResponse>, ApiError> {
    let (_, ws) = resolve_repo_path(&state, &actor, &repo_id).await?;
    let q = query.q.clone();
    let limit = query.limit;
    let res = tokio::task::spawn_blocking(move || workspace::search_workspace(&ws, &q, limit))
        .await
        .map_err(|e| BurlError::Runner(format!("workspace search task failed: {e}")))??;
    Ok(Json(res))
}

pub(super) async fn repo_mkdir(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(repo_id): Path<String>,
    Json(req): Json<MkdirRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_create_jobs(&actor)?;
    let (_, ws) = resolve_repo_path(&state, &actor, &repo_id).await?;
    let created = workspace::create_directory(&ws, &req.path)?;
    Ok(Json(serde_json::json!({ "ok": true, "path": created })))
}

pub(super) async fn repo_rename_path(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(repo_id): Path<String>,
    Json(req): Json<RenamePathRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_create_jobs(&actor)?;
    let (_, ws) = resolve_repo_path(&state, &actor, &repo_id).await?;
    workspace::rename_path(&ws, &req)?;
    Ok(Json(
        serde_json::json!({ "ok": true, "from": req.from, "to": req.to }),
    ))
}

pub(super) async fn repo_delete_file(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(repo_id): Path<String>,
    Query(query): Query<PathQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_create_jobs(&actor)?;
    let (_, ws) = resolve_repo_path(&state, &actor, &repo_id).await?;
    workspace::delete_path(&ws, &query.path)?;
    Ok(Json(serde_json::json!({ "ok": true, "path": query.path })))
}

pub(super) async fn repo_git_status(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(repo_id): Path<String>,
) -> Result<Json<workspace::GitStatusResponse>, ApiError> {
    let (_, ws) = resolve_repo_path(&state, &actor, &repo_id).await?;
    Ok(Json(
        workspace::git_status(workspace::WorkspaceExec::Local(&ws)).await?,
    ))
}

pub(super) async fn repo_git_diff(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(repo_id): Path<String>,
    Query(query): Query<OptionalPathQuery>,
) -> Result<Json<workspace::GitDiffResponse>, ApiError> {
    let (_, ws) = resolve_repo_path(&state, &actor, &repo_id).await?;
    Ok(Json(
        workspace::git_diff(workspace::WorkspaceExec::Local(&ws), query.path.as_deref()).await?,
    ))
}

pub(super) async fn repo_git_stage(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(repo_id): Path<String>,
    Json(req): Json<GitPathRequest>,
) -> Result<Json<workspace::GitActionResponse>, ApiError> {
    require_create_jobs(&actor)?;
    let (_, ws) = resolve_repo_path(&state, &actor, &repo_id).await?;
    Ok(Json(
        workspace::git_stage(workspace::WorkspaceExec::Local(&ws), &req).await?,
    ))
}

pub(super) async fn repo_git_unstage(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(repo_id): Path<String>,
    Json(req): Json<GitPathRequest>,
) -> Result<Json<workspace::GitActionResponse>, ApiError> {
    require_create_jobs(&actor)?;
    let (_, ws) = resolve_repo_path(&state, &actor, &repo_id).await?;
    Ok(Json(
        workspace::git_unstage(workspace::WorkspaceExec::Local(&ws), &req).await?,
    ))
}

pub(super) async fn repo_git_discard(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(repo_id): Path<String>,
    Json(req): Json<GitDiscardRequest>,
) -> Result<Json<workspace::GitActionResponse>, ApiError> {
    require_create_jobs(&actor)?;
    let (_, ws) = resolve_repo_path(&state, &actor, &repo_id).await?;
    Ok(Json(
        workspace::git_discard(workspace::WorkspaceExec::Local(&ws), &req).await?,
    ))
}

pub(super) async fn repo_git_branches(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(repo_id): Path<String>,
) -> Result<Json<workspace::GitBranchesResponse>, ApiError> {
    let (_, ws) = resolve_repo_path(&state, &actor, &repo_id).await?;
    Ok(Json(
        workspace::git_branches(workspace::WorkspaceExec::Local(&ws)).await?,
    ))
}

pub(super) async fn repo_git_checkout(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(repo_id): Path<String>,
    Json(req): Json<GitCheckoutRequest>,
) -> Result<Json<workspace::GitActionResponse>, ApiError> {
    require_create_jobs(&actor)?;
    let (_, ws) = resolve_repo_path(&state, &actor, &repo_id).await?;
    Ok(Json(
        workspace::git_checkout(workspace::WorkspaceExec::Local(&ws), &req).await?,
    ))
}

pub(super) async fn repo_git_fetch(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(repo_id): Path<String>,
) -> Result<Json<workspace::GitActionResponse>, ApiError> {
    require_create_jobs(&actor)?;
    let (_, ws) = resolve_repo_path(&state, &actor, &repo_id).await?;
    let target = WorkspaceTarget::Local(ws.clone());
    let auth = resolve_target_git_auth(&state, &target, actor.user_id).await?;
    Ok(Json(
        workspace::git_fetch(workspace::WorkspaceExec::Local(&ws), auth.as_ref()).await?,
    ))
}

pub(super) async fn repo_git_pull(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(repo_id): Path<String>,
) -> Result<Json<workspace::GitActionResponse>, ApiError> {
    require_create_jobs(&actor)?;
    let (_, ws) = resolve_repo_path(&state, &actor, &repo_id).await?;
    let target = WorkspaceTarget::Local(ws.clone());
    let auth = resolve_target_git_auth(&state, &target, actor.user_id).await?;
    Ok(Json(
        workspace::git_pull(workspace::WorkspaceExec::Local(&ws), auth.as_ref()).await?,
    ))
}

pub(super) async fn repo_git_log(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(repo_id): Path<String>,
    Query(query): Query<GitLogQuery>,
) -> Result<Json<workspace::GitLogResponse>, ApiError> {
    let (_, ws) = resolve_repo_path(&state, &actor, &repo_id).await?;
    Ok(Json(
        workspace::git_log(workspace::WorkspaceExec::Local(&ws), query.limit).await?,
    ))
}

pub(super) async fn repo_git_commit(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(repo_id): Path<String>,
    Json(req): Json<GitCommitRequest>,
) -> Result<Json<workspace::GitActionResponse>, ApiError> {
    require_create_jobs(&actor)?;
    let author = actor_git_author(&actor);
    let (_, ws) = resolve_repo_path(&state, &actor, &repo_id).await?;
    let res =
        workspace::git_commit(workspace::WorkspaceExec::Local(&ws), &req, Some(&author)).await?;
    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "repo.git_committed",
        Some("repo"),
        Some(&repo_id),
        format!("Git commit in repo '{repo_id}': {}", req.message.trim()),
        serde_json::json!({ "repo_id": repo_id, "author": author.name, "email": author.email }),
        ip,
    )
    .await;
    Ok(Json(res))
}

pub(super) async fn repo_git_push(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(repo_id): Path<String>,
) -> Result<Json<workspace::GitActionResponse>, ApiError> {
    require_create_jobs(&actor)?;
    let (_, ws) = resolve_repo_path(&state, &actor, &repo_id).await?;
    let target = WorkspaceTarget::Local(ws.clone());
    let auth = resolve_target_git_auth(&state, &target, actor.user_id).await?;
    let res = workspace::git_push(workspace::WorkspaceExec::Local(&ws), auth.as_ref()).await?;
    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "repo.git_pushed",
        Some("repo"),
        Some(&repo_id),
        format!("Git push succeeded in repo '{repo_id}': {}", res.output),
        serde_json::json!({ "repo_id": repo_id }),
        ip,
    )
    .await;
    Ok(Json(res))
}

pub(super) async fn repo_git_forge_info(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(repo_id): Path<String>,
) -> Result<Json<ForgeRemoteInfo>, ApiError> {
    let (_, ws) = resolve_repo_path(&state, &actor, &repo_id).await?;
    let exec = workspace::WorkspaceExec::Local(&ws);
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
    let default_base = exec.default_base_branch().await;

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

pub(super) async fn repo_git_create_pr(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(repo_id): Path<String>,
    Json(req): Json<GitCreatePrRequest>,
) -> Result<Json<workspace::GitCreatePrResponse>, ApiError> {
    require_create_jobs(&actor)?;
    let (_, ws) = resolve_repo_path(&state, &actor, &repo_id).await?;
    let exec = workspace::WorkspaceExec::Local(&ws);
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
                        "workspace is in detached HEAD state; checkout a branch first".to_string(),
                    )
                })?;
            let base = req
                .base
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .or(exec.default_base_branch().await)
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

    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "repo.pr_created",
        Some("repo"),
        Some(&repo_id),
        format!("Created PR/MR in repo '{repo_id}': {title}"),
        serde_json::json!({ "repo_id": repo_id, "url": res.url, "provider": res.provider }),
        ip,
    )
    .await;
    Ok(Json(res))
}

pub(super) async fn repo_lsp_status(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(repo_id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (_, ws) = resolve_repo_path(&state, &actor, &repo_id).await?;
    let supported = state.manager.local_sandbox_active()
        || (!state.disable_host_lsp && !state.multi_user_mode);
    let servers = if supported {
        lsp::list_available_servers(&ws)
    } else {
        Vec::new()
    };
    Ok(Json(serde_json::json!({
        "supported": supported,
        "sandboxed": state.manager.local_sandbox_active(),
        "servers": servers,
    })))
}

pub(super) async fn repo_lsp_ws(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path((repo_id, language)): Path<(String, String)>,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    require_create_jobs(&actor)?;
    let (_, ws_path) = resolve_repo_path(&state, &actor, &repo_id).await?;
    let permit = Arc::clone(&state.lsp_semaphore)
        .try_acquire_owned()
        .map_err(|_| {
            ApiError(BurlError::InvalidState(
                "maximum concurrent LSP sessions reached on this server; close an existing editor session and retry"
                    .to_string(),
            ))
        })?;
    let (lang, cmd_spec) = lsp::prepare_lsp_session(&language, &ws_path)?;
    let sandbox_exec = state
        .manager
        .prepare_sandboxed_lsp(&actor, &ws_path, &cmd_spec)?;
    let shutdown = state.shutdown_token.clone();
    Ok(ws.on_upgrade(move |socket| async move {
        let _permit = permit;
        lsp::handle_lsp_websocket(socket, lang, cmd_spec, ws_path, shutdown, sandbox_exec).await;
    }))
}

// ---------------------------------------------------------------------------
// Phase 16: LSP Status & WebSocket Bridge (write-gated + bounded concurrency)
// ---------------------------------------------------------------------------

pub(super) async fn get_job_lsp_status(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let _ = load_job_for_view(&state, &actor, id).await?;
    let host_allowed = state.manager.local_sandbox_active()
        || (!state.disable_host_lsp && !state.multi_user_mode);
    match state.manager.resolve_job_workspace_target(id).await? {
        WorkspaceTarget::Local(path) if host_allowed => {
            let servers = lsp::list_available_servers(&path);
            Ok(Json(serde_json::json!({
                "supported": true,
                "sandboxed": state.manager.local_sandbox_active(),
                "servers": servers,
            })))
        }
        _ => Ok(Json(serde_json::json!({
            "supported": false,
            "sandboxed": state.manager.local_sandbox_active(),
            "servers": [],
        }))),
    }
}

pub(super) async fn job_lsp_ws(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path((id, language)): Path<(Uuid, String)>,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    // Language servers can execute workspace build scripts / proc-macros, so require write access.
    let _ = load_job_for_write(&state, &actor, id).await?;
    let ws_path = match state.manager.resolve_job_workspace_target(id).await? {
        WorkspaceTarget::Local(path) => path,
        WorkspaceTarget::RemoteExec(_) => {
            return Err(ApiError::from(BurlError::InvalidRequest(
                "LSP proxy requires a local worktree or mounted shared workspace PVC".to_string(),
            )));
        }
    };
    let permit = Arc::clone(&state.lsp_semaphore)
        .try_acquire_owned()
        .map_err(|_| {
            ApiError(BurlError::InvalidState(
                "maximum concurrent LSP sessions reached on this server; close an existing editor session and retry"
                    .to_string(),
            ))
        })?;
    let (lang, cmd_spec) = lsp::prepare_lsp_session(&language, &ws_path)?;
    let sandbox_exec = state
        .manager
        .prepare_sandboxed_lsp(&actor, &ws_path, &cmd_spec)?;
    let shutdown = state.shutdown_token.clone();
    Ok(ws.on_upgrade(move |socket| async move {
        let _permit = permit;
        lsp::handle_lsp_websocket(socket, lang, cmd_spec, ws_path, shutdown, sandbox_exec).await;
    }))
}
