use super::middleware::{
    actor_can_view_job, actor_git_author, extract_client_ip, load_job_for_view,
    require_create_jobs,
};
use super::{ApiError, AppState};
use crate::auth::record_control_audit;
use crate::forge::{self, ForgeRemoteInfo};
use crate::lsp;
use crate::projects;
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
use burl_core::{
    ActorContext, AgentKind, ApplyJobToProjectRequest, BurlError, CreateJobRequest,
    CreateProjectRequest, CreateProjectTaskRequest, Job, JobComparison, JobVisibility,
    LaunchTaskJobRequest, Pipeline, Project, ProjectJobCounts, ProjectSourceKind, ProjectStats,
    ProjectSummary, ProjectTask, ProjectTaskCounts, ProjectTaskStatus, UpdateProjectRequest,
    UpdateProjectTaskRequest, UploadProjectFilesRequest,
};
use chrono::Utc;
use serde::Deserialize;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use uuid::Uuid;

// ---------------------------------------------------------------------------
// RBAC Helpers
// ---------------------------------------------------------------------------

fn actor_can_view_project(actor: &ActorContext, project: &Project) -> bool {
    actor
        .role
        .can_view_job(project.visibility, actor.owns_job(project.created_by))
}

async fn load_project_for_view(
    state: &AppState,
    actor: &ActorContext,
    id: Uuid,
) -> Result<Project, ApiError> {
    let project = state
        .manager
        .store()
        .get_project(id)
        .await?
        .ok_or_else(|| BurlError::NotFound(format!("project '{id}' not found")))?;
    if !actor_can_view_project(actor, &project) {
        return Err(ApiError(BurlError::Forbidden(
            "you do not have permission to view this private project".to_string(),
        )));
    }
    Ok(project)
}

async fn load_project_for_write(
    state: &AppState,
    actor: &ActorContext,
    id: Uuid,
) -> Result<Project, ApiError> {
    require_create_jobs(actor)?;
    let project = load_project_for_view(state, actor, id).await?;
    if !actor
        .role
        .can_write_job(actor.owns_job(project.created_by))
    {
        return Err(ApiError(BurlError::Forbidden(format!(
            "role '{}' cannot modify this project",
            actor.role
        ))));
    }
    Ok(project)
}

fn project_workspace_dir(project: &Project) -> Result<PathBuf, ApiError> {
    let p = PathBuf::from(&project.workspace_path);
    if !p.exists() {
        return Err(ApiError(BurlError::InvalidState(format!(
            "project workspace directory does not exist on disk: {}",
            p.display()
        ))));
    }
    Ok(p)
}

async fn resolve_project_git_auth(
    state: &AppState,
    ws: &std::path::Path,
    user_id: Option<Uuid>,
) -> Result<Option<crate::settings::GitAuthEnv>, ApiError> {
    let origin = workspace::git_remote_origin_url(ws).await;
    Ok(state
        .settings
        .resolve_git_auth_for_user(origin.as_deref(), None, user_id)
        .await?)
}

fn compute_stats(
    tasks: &[ProjectTask],
    jobs: &[Job],
    pipeline_count: usize,
    comparison_count: usize,
) -> ProjectStats {
    let mut t_counts = ProjectTaskCounts {
        total: tasks.len(),
        ..Default::default()
    };
    for t in tasks {
        match t.status {
            ProjectTaskStatus::Todo => t_counts.todo += 1,
            ProjectTaskStatus::InProgress => t_counts.in_progress += 1,
            ProjectTaskStatus::Blocked => t_counts.blocked += 1,
            ProjectTaskStatus::Done => t_counts.done += 1,
        }
    }

    let mut j_counts = ProjectJobCounts {
        total: jobs.len(),
        ..Default::default()
    };
    for j in jobs {
        if j.status.is_active() {
            j_counts.active += 1;
        } else if j.status == burl_core::JobStatus::Succeeded {
            j_counts.succeeded += 1;
        } else if j.status == burl_core::JobStatus::Failed {
            j_counts.failed += 1;
        }
    }

    ProjectStats {
        tasks: t_counts,
        jobs: j_counts,
        pipeline_count,
        comparison_count,
    }
}

// ---------------------------------------------------------------------------
// Projects CRUD
// ---------------------------------------------------------------------------

pub(super) async fn list_projects(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let store = state.manager.store();
    let visible_projects: Vec<Project> = store
        .list_projects()
        .await?
        .into_iter()
        .filter(|p| actor_can_view_project(&actor, p))
        .collect();

    let all_tasks = store.list_all_project_tasks().await?;
    let all_jobs: Vec<Job> = store
        .list_jobs()
        .await?
        .into_iter()
        .filter(|j| actor_can_view_job(&actor, j))
        .collect();
    let all_pipelines: Vec<Pipeline> = store
        .list_pipelines()
        .await?
        .into_iter()
        .filter(|p| actor.role.can_view_job(p.visibility, actor.owns_job(p.created_by)))
        .collect();
    let all_comparisons: Vec<JobComparison> = store
        .list_comparisons()
        .await?
        .into_iter()
        .filter(|c| actor.role.can_view_job(c.visibility, actor.owns_job(c.created_by)))
        .collect();

    let mut tasks_by_proj: HashMap<Uuid, Vec<ProjectTask>> = HashMap::new();
    for t in all_tasks {
        tasks_by_proj.entry(t.project_id).or_default().push(t);
    }
    let mut jobs_by_proj: HashMap<Uuid, Vec<Job>> = HashMap::new();
    for j in all_jobs {
        if let Some(pid) = j.project_id {
            jobs_by_proj.entry(pid).or_default().push(j);
        }
    }
    let mut pipes_by_proj: HashMap<Uuid, usize> = HashMap::new();
    for p in all_pipelines {
        if let Some(pid) = p.project_id {
            *pipes_by_proj.entry(pid).or_default() += 1;
        }
    }
    let mut cmps_by_proj: HashMap<Uuid, usize> = HashMap::new();
    for c in all_comparisons {
        if let Some(pid) = c.project_id {
            *cmps_by_proj.entry(pid).or_default() += 1;
        }
    }

    let summaries: Vec<ProjectSummary> = visible_projects
        .into_iter()
        .map(|project| {
            let pid = project.id;
            let stats = compute_stats(
                tasks_by_proj.get(&pid).map(Vec::as_slice).unwrap_or(&[]),
                jobs_by_proj.get(&pid).map(Vec::as_slice).unwrap_or(&[]),
                pipes_by_proj.get(&pid).copied().unwrap_or(0),
                cmps_by_proj.get(&pid).copied().unwrap_or(0),
            );
            ProjectSummary { project, stats }
        })
        .collect();

    Ok(Json(serde_json::json!({ "projects": summaries })))
}

pub(super) async fn create_project(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(req): Json<CreateProjectRequest>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    require_create_jobs(&actor)?;

    let name = req.name.trim().to_string();
    if name.is_empty() || name.len() > 120 {
        return Err(ApiError(BurlError::InvalidRequest(
            "project name must be between 1 and 120 characters".to_string(),
        )));
    }
    let description = req
        .description
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let store = state.manager.store();
    let resolved_visibility = req.visibility.unwrap_or(state.default_visibility);
    if resolved_visibility == JobVisibility::Private
        && req.source_kind != ProjectSourceKind::LocalPath
    {
        if let (Some(uid), Some(quota)) = (actor.user_id, state.max_user_storage_bytes) {
            let upload_bytes: u64 = req
                .files
                .iter()
                .map(|f| (f.content_base64.len() as u64 * 3) / 4)
                .sum();
            let layout = state.layout.clone();
            tokio::task::spawn_blocking(move || {
                layout.check_user_quota(uid, upload_bytes, Some(quota))
            })
            .await
            .map_err(|e| BurlError::Runner(format!("quota check task failed: {e}")))??;
        }
    }
    let target_projects_dir = state.layout.projects_dir_for_visibility(
        actor.user_id,
        resolved_visibility == JobVisibility::Private,
    );
    if resolved_visibility == JobVisibility::Private {
        burl_core::ensure_private_dir(&target_projects_dir)?;
    } else {
        std::fs::create_dir_all(&target_projects_dir).map_err(BurlError::Io)?;
    }
    let projects_dir = target_projects_dir.as_path();
    let base_slug = projects::derive_project_slug(&name)?;
    let slug_exists = store.get_project_by_slug(&base_slug).await?.is_some();
    let slug = projects::unique_project_slug(&base_slug, projects_dir, slug_exists);
    let author = actor_git_author(&actor);

    let (workspace_path, repo_url, default_branch) = match req.source_kind {
        ProjectSourceKind::Upload => {
            let (dir, branch) = projects::init_upload_project_dir(
                projects_dir,
                &slug,
                req.default_branch.as_deref(),
                &author,
                &req.files,
            )
            .await?;
            (dir.display().to_string(), None, Some(branch))
        }
        ProjectSourceKind::GitClone => {
            let url = req
                .repo_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    BurlError::InvalidRequest(
                        "repo_url is required when creating a git_clone project".to_string(),
                    )
                })?;
            let auth = state
                .settings
                .resolve_git_auth_for_user(
                    Some(url),
                    req.credential_id.as_deref(),
                    actor.user_id,
                )
                .await?;
            let (dir, branch) = projects::clone_project_repo(
                projects_dir,
                &slug,
                url,
                req.default_branch.as_deref(),
                auth.as_ref(),
            )
            .await?;
            (dir.display().to_string(), Some(url.to_string()), branch)
        }
        ProjectSourceKind::LocalPath => {
            let local_raw = req
                .local_path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    BurlError::InvalidRequest(
                        "local_path is required when creating a local_path project".to_string(),
                    )
                })?;
            if local_raw.starts_with('-') {
                return Err(ApiError(BurlError::InvalidRequest(
                    "local_path cannot start with '-'".to_string(),
                )));
            }
            let candidate = PathBuf::from(local_raw);
            let canonical = std::fs::canonicalize(&candidate).map_err(|_| {
                BurlError::InvalidRequest(format!(
                    "local_path does not exist or is inaccessible: {local_raw}"
                ))
            })?;
            if !canonical.is_dir() {
                return Err(ApiError(BurlError::InvalidRequest(format!(
                    "local_path is not a directory: {local_raw}"
                ))));
            }
            state
                .manager
                .verify_allowed_repo_path_for_actor(&canonical, &actor)
                .await?;
            let origin = projects::detect_git_remote_origin(&canonical).await;
            let branch = req
                .default_branch
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .or(projects::detect_git_branch(&canonical).await);
            (canonical.display().to_string(), origin, branch)
        }
    };

    let now = Utc::now();
    let project = Project {
        id: Uuid::new_v4(),
        slug,
        name,
        description,
        source_kind: req.source_kind,
        repo_url,
        default_branch,
        workspace_path,
        visibility: resolved_visibility,
        created_by: actor.user_id,
        created_by_name: Some(actor.display_name.clone()),
        created_at: now,
        updated_at: now,
    };

    if let Err(e) = store.create_project(&project).await {
        if project.source_kind != ProjectSourceKind::LocalPath {
            let _ = projects::delete_managed_project_dir(projects_dir, &project.workspace_path).await;
        }
        return Err(e.into());
    }

    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        store,
        Some(&actor),
        "project.created",
        Some("project"),
        Some(&project.id.to_string()),
        format!(
            "Created {} project '{}' ({})",
            match project.visibility {
                JobVisibility::Private => "private",
                JobVisibility::Shared => "shared",
            },
            project.name,
            project.source_kind
        ),
        serde_json::json!({
            "slug": project.slug,
            "source_kind": project.source_kind,
            "initial_files": req.files.len(),
        }),
        ip,
    )
    .await;

    let summary = ProjectSummary {
        project,
        stats: ProjectStats::default(),
    };
    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({ "project": summary })),
    ))
}

pub(super) async fn get_project(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let project = load_project_for_view(&state, &actor, id).await?;
    let store = state.manager.store();

    let tasks = store.list_project_tasks(id).await?;
    let jobs: Vec<Job> = store
        .list_jobs_for_project(id)
        .await?
        .into_iter()
        .filter(|j| actor_can_view_job(&actor, j))
        .collect();
    let pipelines: Vec<Pipeline> = store
        .list_pipelines()
        .await?
        .into_iter()
        .filter(|p| {
            p.project_id == Some(id)
                && actor.role.can_view_job(p.visibility, actor.owns_job(p.created_by))
        })
        .collect();
    let comparisons: Vec<JobComparison> = store
        .list_comparisons()
        .await?
        .into_iter()
        .filter(|c| {
            c.project_id == Some(id)
                && actor.role.can_view_job(c.visibility, actor.owns_job(c.created_by))
        })
        .collect();

    let stats = compute_stats(&tasks, &jobs, pipelines.len(), comparisons.len());
    let summary = ProjectSummary { project, stats };

    Ok(Json(serde_json::json!({
        "project": summary,
        "tasks": tasks,
        "jobs": jobs,
        "pipelines": pipelines,
        "comparisons": comparisons,
    })))
}

pub(super) async fn update_project(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(id): Path<Uuid>,
    Json(req): Json<UpdateProjectRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let mut project = load_project_for_write(&state, &actor, id).await?;
    let prev_visibility = project.visibility;

    if let Some(name) = req.name {
        let trimmed = name.trim();
        if trimmed.is_empty() || trimmed.len() > 120 {
            return Err(ApiError(BurlError::InvalidRequest(
                "project name must be between 1 and 120 characters".to_string(),
            )));
        }
        project.name = trimmed.to_string();
    }
    if let Some(desc) = req.description {
        let trimmed = desc.trim();
        project.description = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        };
    }
    if let Some(branch) = req.default_branch {
        let trimmed = branch.trim();
        if trimmed.is_empty() {
            project.default_branch = None;
        } else {
            burl_core::validate_git_ref_name(trimmed)?;
            project.default_branch = Some(trimmed.to_string());
        }
    }
    if let Some(vis) = req.visibility {
        project.visibility = vis;
    }

    let mut moved_paths: Option<(PathBuf, PathBuf)> = None;
    if project.visibility != prev_visibility && project.source_kind != ProjectSourceKind::LocalPath
    {
        let has_active_jobs = state
            .manager
            .store()
            .list_jobs_for_project(id)
            .await?
            .into_iter()
            .any(|j| j.status.is_active());
        if has_active_jobs {
            return Err(ApiError(BurlError::InvalidState(
                "cannot change visibility of a managed project while jobs are actively running against it; wait for them to finish or cancel them first"
                    .to_string(),
            )));
        }

        let src = PathBuf::from(&project.workspace_path);
        let managed_root = std::fs::canonicalize(state.layout.projects_dir())
            .unwrap_or_else(|_| state.layout.projects_dir().to_path_buf());
        let src_canon = std::fs::canonicalize(&src).unwrap_or_else(|_| src.clone());
        let src_is_managed = src_canon.starts_with(&managed_root) && src_canon != managed_root;

        let target_parent = state.layout.projects_dir_for_visibility(
            project.created_by.or(actor.user_id),
            project.visibility == JobVisibility::Private,
        );
        let dest = target_parent.join(&project.slug);
        if src_is_managed && src.exists() && src != dest {
            if project.visibility == JobVisibility::Private {
                if let (Some(uid), Some(quota)) = (
                    project.created_by.or(actor.user_id),
                    state.max_user_storage_bytes,
                ) {
                    let layout = state.layout.clone();
                    tokio::task::spawn_blocking(move || {
                        layout.check_user_quota(uid, 0, Some(quota))
                    })
                    .await
                    .map_err(|e| BurlError::Runner(format!("quota check task failed: {e}")))??;
                }
                burl_core::ensure_private_dir(&target_parent)?;
            } else {
                std::fs::create_dir_all(&target_parent).map_err(BurlError::Io)?;
            }
            burl_core::move_managed_dir(&src, &dest)?;
            project.workspace_path = dest.display().to_string();
            moved_paths = Some((src, dest));
        }
    }

    project.updated_at = Utc::now();

    let saved = match state.manager.store().update_project(&project).await {
        Ok(Some(p)) => p,
        Ok(None) => {
            if let Some((src, dest)) = moved_paths {
                let _ = burl_core::move_managed_dir(&dest, &src);
            }
            return Err(ApiError(BurlError::NotFound(format!(
                "project '{id}' not found"
            ))));
        }
        Err(e) => {
            if let Some((src, dest)) = moved_paths {
                let _ = burl_core::move_managed_dir(&dest, &src);
            }
            return Err(e.into());
        }
    };

    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "project.updated",
        Some("project"),
        Some(&id.to_string()),
        format!("Updated project '{}'", saved.name),
        serde_json::json!({
            "visibility": saved.visibility,
            "workspace_relocated": moved_paths.is_some(),
        }),
        ip,
    )
    .await;

    Ok(Json(serde_json::json!({ "project": saved })))
}

#[derive(Deserialize, Default)]
pub(super) struct DeleteProjectQuery {
    #[serde(default = "default_true")]
    delete_files: bool,
}

fn default_true() -> bool {
    true
}

pub(super) async fn delete_project(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(id): Path<Uuid>,
    Query(query): Query<DeleteProjectQuery>,
) -> Result<StatusCode, ApiError> {
    let project = load_project_for_write(&state, &actor, id).await?;
    let deleted = state.manager.store().delete_project(id).await?;
    if !deleted {
        return Err(ApiError(BurlError::NotFound(format!(
            "project '{id}' not found"
        ))));
    }

    let mut files_removed = false;
    if query.delete_files && project.source_kind != ProjectSourceKind::LocalPath {
        files_removed = projects::delete_managed_project_dir(
            state.manager.projects_dir(),
            &project.workspace_path,
        )
        .await
        .unwrap_or(false);
    }

    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "project.deleted",
        Some("project"),
        Some(&id.to_string()),
        format!("Deleted project '{}'", project.name),
        serde_json::json!({ "slug": project.slug, "files_removed": files_removed }),
        ip,
    )
    .await;

    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------------------
// Project File Upload & Apply Job Back to Project
// ---------------------------------------------------------------------------

pub(super) async fn upload_project_files(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(id): Path<Uuid>,
    Json(req): Json<UploadProjectFilesRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let project = load_project_for_write(&state, &actor, id).await?;
    if project.visibility == JobVisibility::Private
        && project.source_kind != ProjectSourceKind::LocalPath
    {
        if let (Some(uid), Some(quota)) = (
            project.created_by.or(actor.user_id),
            state.max_user_storage_bytes,
        ) {
            let upload_bytes: u64 = req
                .files
                .iter()
                .map(|f| (f.content_base64.len() as u64 * 3) / 4)
                .sum();
            let layout = state.layout.clone();
            tokio::task::spawn_blocking(move || {
                layout.check_user_quota(uid, upload_bytes, Some(quota))
            })
            .await
            .map_err(|e| BurlError::Runner(format!("quota check task failed: {e}")))??;
        }
    }
    let ws = project_workspace_dir(&project)?;
    let author = actor_git_author(&actor);
    let res = projects::upload_files_to_project(&ws, &req, &author).await?;
    let _ = state.manager.store().touch_project(id).await;

    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "project.files_uploaded",
        Some("project"),
        Some(&id.to_string()),
        format!(
            "Uploaded {} file(s) ({} bytes) to project '{}'",
            res.uploaded_count, res.total_bytes, project.name
        ),
        serde_json::json!({
            "uploaded_count": res.uploaded_count,
            "total_bytes": res.total_bytes,
            "commit_sha": res.commit_sha,
        }),
        ip,
    )
    .await;

    Ok(Json(serde_json::json!(res)))
}

pub(super) async fn apply_job_to_project(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path((project_id, job_id)): Path<(Uuid, Uuid)>,
    Json(req): Json<ApplyJobToProjectRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let project = load_project_for_write(&state, &actor, project_id).await?;
    let job = load_job_for_view(&state, &actor, job_id).await?;
    if job.project_id != Some(project_id) {
        return Err(ApiError(BurlError::InvalidRequest(
            "this job does not belong to the specified project".to_string(),
        )));
    }
    if job.status.is_active() {
        return Err(ApiError(BurlError::InvalidState(
            "cannot apply changes from a job that is still running; wait for it to finish or stop it first"
                .to_string(),
        )));
    }

    let project_dir = project_workspace_dir(&project)?;
    let job_target = state.manager.resolve_job_workspace_target(job_id).await?;
    let author = actor_git_author(&actor);

    let mut res = projects::apply_job_to_project(
        &project_dir,
        project.default_branch.as_deref(),
        &job_target,
        state.manager.runner().as_ref(),
        job_id,
        &job.title,
        job.worktree_branch.as_deref(),
        &req,
        &author,
    )
    .await?;

    let _ = state.manager.store().touch_project(project_id).await;
    let _ = state
        .manager
        .mark_job_applied_to_project(job_id, res.commit_sha.as_deref())
        .await;

    if req.mark_task_done {
        if let Some(tid) = job.task_id {
            if let Ok(Some(mut task)) = state.manager.store().get_project_task(tid).await {
                if task.project_id == project_id {
                    task.status = ProjectTaskStatus::Done;
                    task.updated_at = Utc::now();
                    if state.manager.store().update_project_task(&task).await.is_ok() {
                        res.task_marked_done = true;
                    }
                }
            }
        }
    }

    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "project.job_applied",
        Some("project"),
        Some(&project_id.to_string()),
        format!(
            "Applied job '{}' into project '{}' ({})",
            job.title, project.name, res.target_branch
        ),
        serde_json::json!({
            "job_id": job_id,
            "target_branch": res.target_branch,
            "commit_sha": res.commit_sha,
            "squash": req.squash,
            "task_marked_done": res.task_marked_done,
        }),
        ip,
    )
    .await;

    Ok(Json(serde_json::json!(res)))
}

// ---------------------------------------------------------------------------
// Project Tasks CRUD & One-Click Launch
// ---------------------------------------------------------------------------

pub(super) async fn list_project_tasks(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(project_id): Path<Uuid>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let _ = load_project_for_view(&state, &actor, project_id).await?;
    let tasks = state.manager.store().list_project_tasks(project_id).await?;
    Ok(Json(serde_json::json!({ "tasks": tasks })))
}

pub(super) async fn create_project_task(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(project_id): Path<Uuid>,
    Json(req): Json<CreateProjectTaskRequest>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let project = load_project_for_write(&state, &actor, project_id).await?;
    let title = req.title.trim().to_string();
    if title.is_empty() || title.len() > 240 {
        return Err(ApiError(BurlError::InvalidRequest(
            "task title must be between 1 and 240 characters".to_string(),
        )));
    }
    if let Some(b) = req.base_branch.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        burl_core::validate_git_ref_name(b)?;
    }

    let labels: Vec<String> = req
        .labels
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .take(20)
        .collect();

    let now = Utc::now();
    let task = ProjectTask {
        id: Uuid::new_v4(),
        project_id,
        title,
        description: req.description.trim().to_string(),
        status: req.status,
        priority: req.priority,
        labels,
        default_agent: req.default_agent,
        default_model: req
            .default_model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string),
        base_branch: req
            .base_branch
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string),
        latest_job_id: None,
        created_by: actor.user_id,
        created_by_name: Some(actor.display_name.clone()),
        created_at: now,
        updated_at: now,
    };

    state.manager.store().create_project_task(&task).await?;

    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "project.task_created",
        Some("project_task"),
        Some(&task.id.to_string()),
        format!("Created task '{}' in project '{}'", task.title, project.name),
        serde_json::json!({ "project_id": project_id, "priority": task.priority }),
        ip,
    )
    .await;

    Ok((StatusCode::CREATED, Json(serde_json::json!({ "task": task }))))
}

pub(super) async fn update_project_task(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path((project_id, task_id)): Path<(Uuid, Uuid)>,
    Json(req): Json<UpdateProjectTaskRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let _ = load_project_for_write(&state, &actor, project_id).await?;
    let mut task = state
        .manager
        .store()
        .get_project_task(task_id)
        .await?
        .ok_or_else(|| BurlError::NotFound(format!("task '{task_id}' not found")))?;
    if task.project_id != project_id {
        return Err(ApiError(BurlError::NotFound(format!(
            "task '{task_id}' not found in project '{project_id}'"
        ))));
    }

    if let Some(title) = req.title {
        let trimmed = title.trim();
        if trimmed.is_empty() || trimmed.len() > 240 {
            return Err(ApiError(BurlError::InvalidRequest(
                "task title must be between 1 and 240 characters".to_string(),
            )));
        }
        task.title = trimmed.to_string();
    }
    if let Some(desc) = req.description {
        task.description = desc.trim().to_string();
    }
    if let Some(status) = req.status {
        task.status = status;
    }
    if let Some(priority) = req.priority {
        task.priority = priority;
    }
    if let Some(labels) = req.labels {
        task.labels = labels
            .into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .take(20)
            .collect();
    }
    if let Some(agent_opt) = req.default_agent {
        task.default_agent = agent_opt;
    }
    if let Some(model_opt) = req.default_model {
        task.default_model = model_opt
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
    }
    if let Some(branch_opt) = req.base_branch {
        task.base_branch = match branch_opt
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(b) => {
                burl_core::validate_git_ref_name(b)?;
                Some(b.to_string())
            }
            None => None,
        };
    }
    task.updated_at = Utc::now();

    let updated = state
        .manager
        .store()
        .update_project_task(&task)
        .await?
        .ok_or_else(|| BurlError::NotFound(format!("task '{task_id}' not found")))?;

    Ok(Json(serde_json::json!({ "task": updated })))
}

pub(super) async fn delete_project_task(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path((project_id, task_id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, ApiError> {
    let _ = load_project_for_write(&state, &actor, project_id).await?;
    let task = state
        .manager
        .store()
        .get_project_task(task_id)
        .await?
        .ok_or_else(|| BurlError::NotFound(format!("task '{task_id}' not found")))?;
    if task.project_id != project_id {
        return Err(ApiError(BurlError::NotFound(format!(
            "task '{task_id}' not found in project '{project_id}'"
        ))));
    }
    state.manager.store().delete_project_task(task_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn launch_project_task_job(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path((project_id, task_id)): Path<(Uuid, Uuid)>,
    Json(req): Json<LaunchTaskJobRequest>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let project = load_project_for_write(&state, &actor, project_id).await?;
    let task = state
        .manager
        .store()
        .get_project_task(task_id)
        .await?
        .ok_or_else(|| BurlError::NotFound(format!("task '{task_id}' not found")))?;
    if task.project_id != project_id {
        return Err(ApiError(BurlError::NotFound(format!(
            "task '{task_id}' not found in project '{project_id}'"
        ))));
    }

    let prompt = req
        .prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| {
            if task.description.trim().is_empty() {
                task.title.clone()
            } else {
                format!("{}\n\n{}", task.title, task.description)
            }
        });

    let agent = req
        .agent
        .or(task.default_agent)
        .unwrap_or(AgentKind::Native);
    let model = req.model.or_else(|| task.default_model.clone());
    let base_branch = req
        .base_branch
        .or_else(|| task.base_branch.clone())
        .or_else(|| project.default_branch.clone());

    let job_req = CreateJobRequest {
        title: Some(task.title.clone()),
        prompt,
        agent,
        runtime_plugin_id: req.runtime_plugin_id,
        repo_path: None, // automatically resolved from project
        base_branch,
        command_override: req.command_override,
        model,
        require_approval: req.require_approval,
        max_turns: req.max_turns,
        max_cost_usd: req.max_cost_usd,
        thinking_token_budget: req.thinking_token_budget,
        orchestrator_model: req.orchestrator_model,
        orchestrator_thinking_token_budget: req.orchestrator_thinking_token_budget,
        system_prompt: None,
        system_prompt_replace: false,
        visibility: Some(req.visibility.unwrap_or(project.visibility)),
        project_id: Some(project_id),
        task_id: Some(task_id),
        runner_tags: Vec::new(),
        queue: None,
        auto_spawn_jobs: None,
        auto_spawn_max_depth: None,
        auto_spawn_max_children: None,
    };

    let job = state.manager.create_and_start_job(job_req, &actor).await?;
    let refreshed_task = state.manager.store().get_project_task(task_id).await?;

    let ip = extract_client_ip(&state, &headers, Some(peer));
    record_control_audit(
        state.manager.store(),
        Some(&actor),
        "project.task_launched",
        Some("project_task"),
        Some(&task_id.to_string()),
        format!(
            "Launched job '{}' for task '{}' in project '{}'",
            job.title, task.title, project.name
        ),
        serde_json::json!({ "project_id": project_id, "job_id": job.id, "agent": job.agent }),
        ip,
    )
    .await;

    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({ "job": job, "task": refreshed_task })),
    ))
}

// ---------------------------------------------------------------------------
// Project Workspace Files, Git & LSP Endpoints (Scope: `project`)
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub(super) struct PathQuery {
    #[serde(default)]
    path: String,
}

#[derive(Deserialize)]
pub(super) struct SearchQuery {
    #[serde(default)]
    q: String,
    #[serde(default = "default_search_limit")]
    limit: usize,
}

fn default_search_limit() -> usize {
    120
}

#[derive(Deserialize)]
pub(super) struct GitLogQuery {
    #[serde(default = "default_git_log_limit")]
    limit: usize,
}

fn default_git_log_limit() -> usize {
    30
}

pub(super) async fn project_list_files(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
    Query(query): Query<PathQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let project = load_project_for_view(&state, &actor, id).await?;
    let ws = project_workspace_dir(&project)?;
    let entries = workspace::list_directory(&ws, &query.path)?;
    Ok(Json(serde_json::json!({
        "path": if query.path.trim().is_empty() { "." } else { query.path.trim() },
        "entries": entries,
    })))
}

pub(super) async fn project_list_file_index(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let project = load_project_for_view(&state, &actor, id).await?;
    let ws = project_workspace_dir(&project)?;
    let files = tokio::task::spawn_blocking(move || workspace::list_file_index(&ws))
        .await
        .map_err(|e| BurlError::Runner(format!("file index task failed: {e}")))??;
    Ok(Json(serde_json::json!({ "files": files })))
}

pub(super) async fn project_read_file(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
    Query(query): Query<PathQuery>,
) -> Result<Json<workspace::FileContentResponse>, ApiError> {
    let project = load_project_for_view(&state, &actor, id).await?;
    let ws = project_workspace_dir(&project)?;
    Ok(Json(workspace::read_workspace_file(&ws, &query.path)?))
}

pub(super) async fn project_write_file(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
    Json(req): Json<WriteFileRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let project = load_project_for_write(&state, &actor, id).await?;
    if project.visibility == JobVisibility::Private
        && project.source_kind != ProjectSourceKind::LocalPath
    {
        if let (Some(uid), Some(quota)) = (
            project.created_by.or(actor.user_id),
            state.max_user_storage_bytes,
        ) {
            let layout = state.layout.clone();
            let extra = req.content.len() as u64;
            tokio::task::spawn_blocking(move || layout.check_user_quota(uid, extra, Some(quota)))
                .await
                .map_err(|e| BurlError::Runner(format!("quota check task failed: {e}")))??;
        }
    }
    let ws = project_workspace_dir(&project)?;
    workspace::write_workspace_file(&ws, &req)?;
    let _ = state.manager.store().touch_project(id).await;
    Ok(Json(serde_json::json!({ "ok": true, "path": req.path })))
}

pub(super) async fn project_search_files(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
    Query(query): Query<SearchQuery>,
) -> Result<Json<workspace::WorkspaceSearchResponse>, ApiError> {
    let project = load_project_for_view(&state, &actor, id).await?;
    let ws = project_workspace_dir(&project)?;
    let q = query.q.clone();
    let limit = query.limit;
    let res = tokio::task::spawn_blocking(move || workspace::search_workspace(&ws, &q, limit))
        .await
        .map_err(|e| BurlError::Runner(format!("workspace search task failed: {e}")))??;
    Ok(Json(res))
}

pub(super) async fn project_mkdir(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
    Json(req): Json<MkdirRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let project = load_project_for_write(&state, &actor, id).await?;
    let ws = project_workspace_dir(&project)?;
    let created = workspace::create_directory(&ws, &req.path)?;
    Ok(Json(serde_json::json!({ "ok": true, "path": created })))
}

pub(super) async fn project_rename_path(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
    Json(req): Json<RenamePathRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let project = load_project_for_write(&state, &actor, id).await?;
    let ws = project_workspace_dir(&project)?;
    workspace::rename_path(&ws, &req)?;
    Ok(Json(
        serde_json::json!({ "ok": true, "from": req.from, "to": req.to }),
    ))
}

pub(super) async fn project_delete_file(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
    Query(query): Query<PathQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let project = load_project_for_write(&state, &actor, id).await?;
    let ws = project_workspace_dir(&project)?;
    workspace::delete_path(&ws, &query.path)?;
    Ok(Json(serde_json::json!({ "ok": true, "path": query.path })))
}

pub(super) async fn project_git_status(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
) -> Result<Json<workspace::GitStatusResponse>, ApiError> {
    let project = load_project_for_view(&state, &actor, id).await?;
    let ws = project_workspace_dir(&project)?;
    let status = workspace::git_status(workspace::WorkspaceExec::Local(&ws)).await?;
    Ok(Json(status))
}

pub(super) async fn project_git_diff(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
    Query(query): Query<PathQuery>,
) -> Result<Json<workspace::GitDiffResponse>, ApiError> {
    let project = load_project_for_view(&state, &actor, id).await?;
    let ws = project_workspace_dir(&project)?;
    let path_opt = (!query.path.trim().is_empty()).then_some(query.path.as_str());
    let diff = workspace::git_diff(workspace::WorkspaceExec::Local(&ws), path_opt).await?;
    Ok(Json(diff))
}

pub(super) async fn project_git_stage(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
    Json(req): Json<GitPathRequest>,
) -> Result<Json<workspace::GitActionResponse>, ApiError> {
    let project = load_project_for_write(&state, &actor, id).await?;
    let ws = project_workspace_dir(&project)?;
    Ok(Json(
        workspace::git_stage(workspace::WorkspaceExec::Local(&ws), &req).await?,
    ))
}

pub(super) async fn project_git_unstage(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
    Json(req): Json<GitPathRequest>,
) -> Result<Json<workspace::GitActionResponse>, ApiError> {
    let project = load_project_for_write(&state, &actor, id).await?;
    let ws = project_workspace_dir(&project)?;
    Ok(Json(
        workspace::git_unstage(workspace::WorkspaceExec::Local(&ws), &req).await?,
    ))
}

pub(super) async fn project_git_discard(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
    Json(req): Json<GitDiscardRequest>,
) -> Result<Json<workspace::GitActionResponse>, ApiError> {
    let project = load_project_for_write(&state, &actor, id).await?;
    let ws = project_workspace_dir(&project)?;
    Ok(Json(
        workspace::git_discard(workspace::WorkspaceExec::Local(&ws), &req).await?,
    ))
}

pub(super) async fn project_git_branches(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
) -> Result<Json<workspace::GitBranchesResponse>, ApiError> {
    let project = load_project_for_view(&state, &actor, id).await?;
    let ws = project_workspace_dir(&project)?;
    let branches = workspace::git_branches(workspace::WorkspaceExec::Local(&ws)).await?;
    Ok(Json(branches))
}

pub(super) async fn project_git_checkout(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
    Json(req): Json<GitCheckoutRequest>,
) -> Result<Json<workspace::GitActionResponse>, ApiError> {
    let project = load_project_for_write(&state, &actor, id).await?;
    let ws = project_workspace_dir(&project)?;
    Ok(Json(
        workspace::git_checkout(workspace::WorkspaceExec::Local(&ws), &req).await?,
    ))
}

pub(super) async fn project_git_fetch(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
) -> Result<Json<workspace::GitActionResponse>, ApiError> {
    let project = load_project_for_write(&state, &actor, id).await?;
    let ws = project_workspace_dir(&project)?;
    let auth = resolve_project_git_auth(&state, &ws, actor.user_id).await?;
    let res = workspace::git_fetch(workspace::WorkspaceExec::Local(&ws), auth.as_ref()).await?;
    Ok(Json(res))
}

pub(super) async fn project_git_pull(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
) -> Result<Json<workspace::GitActionResponse>, ApiError> {
    let project = load_project_for_write(&state, &actor, id).await?;
    let ws = project_workspace_dir(&project)?;
    let auth = resolve_project_git_auth(&state, &ws, actor.user_id).await?;
    let res = workspace::git_pull(workspace::WorkspaceExec::Local(&ws), auth.as_ref()).await?;
    Ok(Json(res))
}

pub(super) async fn project_git_log(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
    Query(query): Query<GitLogQuery>,
) -> Result<Json<workspace::GitLogResponse>, ApiError> {
    let project = load_project_for_view(&state, &actor, id).await?;
    let ws = project_workspace_dir(&project)?;
    let res = workspace::git_log(workspace::WorkspaceExec::Local(&ws), query.limit).await?;
    Ok(Json(res))
}

pub(super) async fn project_git_commit(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
    Json(req): Json<GitCommitRequest>,
) -> Result<Json<workspace::GitActionResponse>, ApiError> {
    let project = load_project_for_write(&state, &actor, id).await?;
    let ws = project_workspace_dir(&project)?;
    let author = actor_git_author(&actor);
    let res =
        workspace::git_commit(workspace::WorkspaceExec::Local(&ws), &req, Some(&author)).await?;
    Ok(Json(res))
}

pub(super) async fn project_git_push(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
) -> Result<Json<workspace::GitActionResponse>, ApiError> {
    let project = load_project_for_write(&state, &actor, id).await?;
    let ws = project_workspace_dir(&project)?;
    let auth = resolve_project_git_auth(&state, &ws, actor.user_id).await?;
    let res = workspace::git_push(workspace::WorkspaceExec::Local(&ws), auth.as_ref()).await?;
    Ok(Json(res))
}

pub(super) async fn project_git_forge_info(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
) -> Result<Json<ForgeRemoteInfo>, ApiError> {
    let project = load_project_for_view(&state, &actor, id).await?;
    let ws = project_workspace_dir(&project)?;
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

pub(super) async fn project_git_create_pr(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(id): Path<Uuid>,
    Json(req): Json<GitCreatePrRequest>,
) -> Result<Json<workspace::GitCreatePrResponse>, ApiError> {
    let project = load_project_for_write(&state, &actor, id).await?;
    let ws = project_workspace_dir(&project)?;
    let title = req.title.trim();
    if title.is_empty() {
        return Err(BurlError::InvalidRequest("PR title cannot be empty".to_string()).into());
    }
    let exec = workspace::WorkspaceExec::Local(&ws);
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
                        "Cannot create PR from a detached HEAD; checkout a branch first"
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
                "No HTTPS Personal Access Token configured for '{}' ({}). Add an HTTPS Token credential in Settings → Git Credentials.",
                remote.host,
                remote.kind.display_name(),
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
        "project.pr_created",
        Some("project"),
        Some(&id.to_string()),
        format!("Created PR/MR in project '{}': {title}", project.name),
        serde_json::json!({ "url": res.url, "provider": res.provider }),
        ip,
    )
    .await;
    Ok(Json(res))
}

pub(super) async fn project_lsp_status(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let project = load_project_for_view(&state, &actor, id).await?;
    let ws = project_workspace_dir(&project)?;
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

pub(super) async fn project_lsp_ws(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path((id, language)): Path<(Uuid, String)>,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let project = load_project_for_write(&state, &actor, id).await?;
    let ws_path = project_workspace_dir(&project)?;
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
