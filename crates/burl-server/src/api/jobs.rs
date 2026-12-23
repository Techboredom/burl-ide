use super::middleware::{
    actor_can_view_job, extract_client_ip, load_job_for_approve_or_halt, load_job_for_view,
    load_job_for_write, require_create_jobs, require_system_admin,
};
use super::{attachment_response, ApiError, AppState};
use crate::audit;
use crate::auth::record_control_audit;
use axum::extract::connect_info::ConnectInfo;
use axum::extract::{Extension, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::Json;
use burl_core::{
    ActorContext, AgentKind, ApprovalDecisionRequest, AuditQueryFilter, BurlError,
    ComparisonDetail, CreateComparisonRequest, CreateJobRequest, Job, JobVisibility,
    PromoteWinnerRequest, ResumeJobRequest, RewindJobRequest, SteerJobRequest,
};
use serde::Deserialize;
use std::collections::HashSet;
use std::net::SocketAddr;
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Jobs CRUD & Lifecycle (RBAC + Visibility + Attribution)
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default)]
pub(super) struct ListJobsQuery {
    #[serde(default)]
    project_id: Option<Uuid>,
    #[serde(default)]
    task_id: Option<Uuid>,
}

pub(super) async fn list_jobs(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Query(query): Query<ListJobsQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let raw_jobs = if let Some(tid) = query.task_id {
        state.manager.store().list_jobs_for_task(tid).await?
    } else if let Some(pid) = query.project_id {
        state.manager.store().list_jobs_for_project(pid).await?
    } else {
        state.manager.store().list_jobs().await?
    };
    let jobs: Vec<Job> = raw_jobs
        .into_iter()
        .filter(|j| actor_can_view_job(&actor, j))
        .collect();
    Ok(Json(serde_json::json!({ "jobs": jobs })))
}

pub(super) async fn create_job(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(req): Json<CreateJobRequest>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    require_create_jobs(&actor)?;
    if let (Some(uid), Some(quota)) = (actor.user_id, state.max_user_storage_bytes) {
        let layout = state.layout.clone();
        tokio::task::spawn_blocking(move || layout.check_user_quota(uid, 0, Some(quota)))
            .await
            .map_err(|e| BurlError::Runner(format!("quota check task failed: {e}")))??;
    }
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

pub(super) async fn get_job(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let job = load_job_for_view(&state, &actor, id).await?;
    Ok(Json(serde_json::json!({ "job": job })))
}

pub(super) async fn get_job_presence(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let _ = load_job_for_view(&state, &actor, id).await?;
    let participants = state.presence.list(id);
    Ok(Json(serde_json::json!({ "participants": participants })))
}

pub(super) async fn cancel_job(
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

pub(super) async fn retry_job(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    require_create_jobs(&actor)?;
    let _ = load_job_for_view(&state, &actor, id).await?;
    let job = state.manager.retry_job(id, &actor).await?;
    Ok((StatusCode::CREATED, Json(serde_json::json!({ "job": job }))))
}

pub(super) async fn resume_job(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
    req: Option<Json<ResumeJobRequest>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let _ = load_job_for_write(&state, &actor, id).await?;
    let body = req
        .map(|Json(r)| r)
        .unwrap_or(ResumeJobRequest { prompt: None });
    let job = state.manager.resume_job(id, body, &actor).await?;
    Ok(Json(serde_json::json!({ "job": job })))
}

pub(super) async fn list_job_checkpoints(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let _ = load_job_for_view(&state, &actor, id).await?;
    let checkpoints = state.manager.list_turn_checkpoints(id).await?;
    Ok(Json(serde_json::json!({ "checkpoints": checkpoints })))
}

pub(super) async fn rewind_job(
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

pub(super) async fn pause_job(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let _ = load_job_for_approve_or_halt(&state, &actor, id).await?;
    let job = state.manager.pause_job(id).await?;
    Ok(Json(serde_json::json!({ "job": job })))
}

pub(super) async fn unpause_job(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let _ = load_job_for_approve_or_halt(&state, &actor, id).await?;
    let job = state.manager.unpause_job(id).await?;
    Ok(Json(serde_json::json!({ "job": job })))
}

pub(super) async fn steer_job(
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

pub(super) async fn resolve_approval(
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

pub(super) async fn delete_job(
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

// ---------------------------------------------------------------------------
// Phase 8A/8B: Audit Trail Query & Compliance Export Endpoints
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default)]
pub(super) struct AuditExportFormatQuery {
    #[serde(default)]
    format: Option<String>,
}

#[derive(Deserialize, Default)]
pub(super) struct GlobalAuditQuery {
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

pub(super) async fn get_job_audit(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
) -> Result<Json<burl_core::JobAuditSummary>, ApiError> {
    let summary = verify_job_audit_access(&state, &actor, id).await?;
    Ok(Json(summary))
}

pub(super) async fn export_job_audit(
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

pub(super) async fn list_audit_commands(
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

pub(super) async fn list_audit_changes(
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

pub(super) async fn export_global_audit(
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

// ---------------------------------------------------------------------------
// Phase 18: Parallel "Best-of-N" / Model Arena Comparisons
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, Default)]
pub(super) struct DeleteComparisonQuery {
    #[serde(default)]
    delete_jobs: bool,
}

pub(super) async fn list_comparisons(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let comparisons = state.manager.list_comparisons(&actor).await?;
    Ok(Json(serde_json::json!({ "comparisons": comparisons })))
}

pub(super) async fn create_comparison(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(req): Json<CreateComparisonRequest>,
) -> Result<(StatusCode, Json<ComparisonDetail>), ApiError> {
    require_create_jobs(&actor)?;
    let detail = state.manager.create_comparison(req, &actor).await?;
    let ip = extract_client_ip(&state, &headers, Some(peer));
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
        ip,
    )
    .await;
    Ok((StatusCode::CREATED, Json(detail)))
}

pub(super) async fn get_comparison(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    Path(id): Path<Uuid>,
) -> Result<Json<ComparisonDetail>, ApiError> {
    let detail = state.manager.get_comparison(id, &actor).await?;
    Ok(Json(detail))
}

pub(super) async fn promote_comparison_winner(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(id): Path<Uuid>,
    Json(req): Json<PromoteWinnerRequest>,
) -> Result<Json<ComparisonDetail>, ApiError> {
    let cleanup = req.cleanup_losers;
    let winner_id = req.winner_job_id;
    let detail = state
        .manager
        .promote_comparison_winner(id, req, &actor)
        .await?;
    let ip = extract_client_ip(&state, &headers, Some(peer));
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
        ip,
    )
    .await;
    Ok(Json(detail))
}

pub(super) async fn delete_comparison(
    State(state): State<AppState>,
    Extension(actor): Extension<ActorContext>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(id): Path<Uuid>,
    Query(query): Query<DeleteComparisonQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let deleted = state
        .manager
        .delete_comparison(id, query.delete_jobs, &actor)
        .await?;
    if deleted {
        let ip = extract_client_ip(&state, &headers, Some(peer));
        record_control_audit(
            state.manager.store(),
            Some(&actor),
            "comparison.deleted",
            Some("comparison"),
            Some(&id.to_string()),
            format!("Deleted comparison (delete_jobs={})", query.delete_jobs),
            serde_json::json!({ "delete_jobs": query.delete_jobs }),
            ip,
        )
        .await;
    }
    Ok(Json(serde_json::json!({ "deleted": deleted })))
}
